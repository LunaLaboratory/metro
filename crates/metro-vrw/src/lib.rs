#![forbid(unsafe_code)]

//! Write transaction coordinator (D33).
//!
//! `metro-vrw` owns repository/worktree writes: locks, atomic replace,
//! durability policy, path validation and staging. It intentionally has no
//! dependency on `metro-core`, so index/ref encoding stays in core. For v1 the
//! public surface is deliberately small and byte-oriented.

use std::collections::BTreeSet;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

use metro_domain::{LineId, Object, ObjectId};
use metro_storage::{Durability, ObjectStore, StorageError};

pub mod object;
pub mod pack;
pub mod write;

pub use metro_storage::Durability as PolicyDurability;
pub use write::{
    atomic_replace, atomic_replace_with, atomic_write, atomic_write_with, fsync_directory,
    fsync_directory_with, init_layout, remove_dir_all, remove_file, rename_dir,
    write_internal_file, write_worktree_file, WriterLock, WORKTREE_TEMP_PREFIX,
};

/// Identity of a running addon. Attached to every addon write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AddonIdentity {
    pub name: String,
    pub version: String,
    pub digest: String,
    pub key_id: String,
    pub session: String,
}

/// Who is performing the write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Actor {
    Core,
    Cli,
    Addon(AddonIdentity),
}

impl Actor {
    pub fn is_addon(&self) -> bool {
        matches!(self, Self::Addon(_))
    }
}

/// Lock scope for a transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Line(LineId),
    Repo,
}

/// Durability policy for a VRW instance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Policy {
    pub durability: Durability,
}

impl Policy {
    pub fn critical() -> Self {
        Self {
            durability: Durability::Critical,
        }
    }

    pub fn unsafe_mode() -> Self {
        Self {
            durability: Durability::Unsafe,
        }
    }
}

/// Errors returned by VRW. `metro-core` maps these to its own error type.
#[derive(Debug)]
pub enum VrwError {
    Storage(StorageError),
    PathDenied(String),
    CapabilityDenied(String),
    LockBusy,
    Conflict(String),
    Staging(String),
    Audit(String),
    Unsupported(String),
    Other(String),
}

impl fmt::Display for VrwError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Storage(error) => write!(f, "{error}"),
            Self::PathDenied(message) => write!(f, "path denied: {message}"),
            Self::CapabilityDenied(message) => write!(f, "capability denied: {message}"),
            Self::LockBusy => f.write_str("repository is busy"),
            Self::Conflict(message) => write!(f, "write conflict: {message}"),
            Self::Staging(message) => write!(f, "staging error: {message}"),
            Self::Audit(message) => write!(f, "audit error: {message}"),
            Self::Unsupported(message) => write!(f, "unsupported: {message}"),
            Self::Other(message) => f.write_str(message),
        }
    }
}

impl std::error::Error for VrwError {}

impl From<StorageError> for VrwError {
    fn from(error: StorageError) -> Self {
        match error {
            StorageError::LockBusy => Self::LockBusy,
            other => Self::Storage(other),
        }
    }
}

impl VrwError {
    pub fn is_retryable(&self) -> bool {
        matches!(self, Self::LockBusy)
    }
}

/// A normalized worktree-relative path using `/` separators.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RelPath(String);

impl RelPath {
    pub fn parse(value: &str) -> Result<Self, VrwError> {
        validate_relative(value, false)?;
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A normalized `.metro`-relative path. Only an allowlist is writable.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct RepoPath(String);

const REPO_ALLOW: &[&str] = &[
    "refs/",
    "index",
    "index.next",
    "config.toml",
    "line.toml",
    "current",
    "views/",
    "view",
    "lines/",
    "pins.toml",
    "branchline.toml",
    "sideline.toml",
    "remotes.toml",
    "merge.toml",
    "audit/",
    "addons/",
    "packages/",
    "cache/addons/",
    "keys/",
    "packs/",
];

const REPO_DENY: &[&str] = &["objects/", "locks/", "tmp/"];

impl RepoPath {
    pub fn parse(value: &str) -> Result<Self, VrwError> {
        validate_relative(value, true)?;
        if REPO_DENY
            .iter()
            .any(|prefix| value == *prefix || value.starts_with(prefix))
        {
            return Err(VrwError::PathDenied(format!(
                "path is reserved for VRW internals: {value}"
            )));
        }
        let allowed = REPO_ALLOW.iter().any(|prefix| {
            if prefix.ends_with('/') {
                value.starts_with(prefix) && value.len() > prefix.len()
            } else {
                value == *prefix
            }
        });
        if !allowed {
            return Err(VrwError::PathDenied(format!(
                "not an allowed repo path: {value}"
            )));
        }
        Ok(Self(value.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// A write target. `Repo` is restricted to `Actor::Core`/`Actor::Cli`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WritePath {
    Worktree(RelPath),
    Repo(RepoPath),
}

/// A worktree change applied by a transaction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorktreeChange {
    Put { path: RelPath, bytes: Vec<u8> },
    Delete { path: RelPath },
    Rename { from: RelPath, to: RelPath },
}

fn validate_relative(value: &str, repo: bool) -> Result<(), VrwError> {
    if value.is_empty() {
        return Err(VrwError::PathDenied("empty path".to_owned()));
    }
    if value.len() > 32_767 {
        return Err(VrwError::PathDenied("path is too long".to_owned()));
    }
    if value.contains('\0') || value.contains('\\') || value.contains(':') {
        return Err(VrwError::PathDenied(format!(
            "invalid character in path: {value}"
        )));
    }
    if value.starts_with('/') {
        return Err(VrwError::PathDenied(format!(
            "absolute path is not allowed: {value}"
        )));
    }
    for component in value.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(VrwError::PathDenied(format!(
                "invalid path component in: {value}"
            )));
        }
        if !repo && component == ".metro" {
            return Err(VrwError::PathDenied(format!(
                "worktree path must not target .metro: {value}"
            )));
        }
        if is_windows_reserved(component) {
            return Err(VrwError::PathDenied(format!(
                "reserved Windows name in path: {value}"
            )));
        }
    }
    Ok(())
}

fn is_windows_reserved(component: &str) -> bool {
    let upper = component.to_ascii_uppercase();
    let stem = upper.split('.').next().unwrap_or("");
    matches!(
        stem,
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// A set of VRW locks held for the duration of the guard.
///
/// The guard is opaque: dropping it releases the underlying `WriterLock`s.
pub struct HeldLocks {
    _locks: Vec<WriterLock>,
}

/// A write transaction. The lock and `ObjectStore` live for the whole closure.
pub struct Tx<'a> {
    root: &'a Path,
    metro_dir: &'a Path,
    policy: Policy,
    actor: Actor,
    store: ObjectStore,
    /// Directories whose object entries changed but are not fsynced yet.
    pending: Mutex<BTreeSet<PathBuf>>,
    _lock: Option<WriterLock>,
}

impl Tx<'_> {
    pub fn actor(&self) -> &Actor {
        &self.actor
    }

    pub fn policy(&self) -> Policy {
        self.policy
    }

    pub fn read_repo_file(&self, path: &RepoPath) -> Result<Option<Vec<u8>>, VrwError> {
        let path = self.metro_dir.join(path.as_str());
        match fs::read(path) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(VrwError::Storage(error.into())),
        }
    }

    pub fn write_repo_file(&self, path: &RepoPath, bytes: &[u8]) -> Result<(), VrwError> {
        self.require_privileged("repo file write")?;
        let target = self.metro_dir.join(path.as_str());
        atomic_write_with(&target, bytes, self.policy.durability)?;
        Ok(())
    }

    pub fn remove_repo_file(&self, path: &RepoPath) -> Result<(), VrwError> {
        self.require_privileged("repo file remove")?;
        let target = self.metro_dir.join(path.as_str());
        match fs::remove_file(&target) {
            Ok(()) => {
                if let Some(parent) = target.parent() {
                    fsync_directory_with(parent, self.policy.durability)?;
                }
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(VrwError::Storage(error.into())),
        }
    }

    /// Rename one repo file to another, replacing the destination.
    pub fn rename_repo_file(&self, from: &RepoPath, to: &RepoPath) -> Result<(), VrwError> {
        self.require_privileged("repo file rename")?;
        let source = self.metro_dir.join(from.as_str());
        let destination = self.metro_dir.join(to.as_str());
        atomic_replace_with(&source, &destination, self.policy.durability)?;
        Ok(())
    }

    pub fn write_objects(&self, objects: &[Object]) -> Result<Vec<ObjectId>, VrwError> {
        self.require_privileged("object write")?;
        let mut ids = Vec::with_capacity(objects.len());
        {
            let mut pending = self
                .pending
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for object in objects {
                ids.push(object::write_object_deferred(
                    &self.store,
                    object,
                    &mut pending,
                )?);
            }
            object::flush_pending(&self.store, &mut pending)?;
        }
        Ok(ids)
    }

    pub fn write_object_deferred(&self, object: &Object) -> Result<ObjectId, VrwError> {
        self.require_privileged("object write")?;
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Ok(object::write_object_deferred(
            &self.store,
            object,
            &mut pending,
        )?)
    }

    pub fn write_object(&self, object: &Object) -> Result<ObjectId, VrwError> {
        self.require_privileged("object write")?;
        Ok(object::write_object(&self.store, object)?)
    }

    pub fn flush_objects(&self) -> Result<(), VrwError> {
        self.require_privileged("object flush")?;
        let mut pending = self
            .pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        object::flush_pending(&self.store, &mut pending)?;
        Ok(())
    }

    pub fn apply_worktree(&self, changes: &[WorktreeChange]) -> Result<(), VrwError> {
        self.require_privileged("worktree write")?;
        let mut touched = BTreeSet::new();
        for change in changes {
            match change {
                WorktreeChange::Put { path, bytes } => {
                    write_worktree_file(&self.root.join(path.as_str()), bytes, &mut touched)?;
                }
                WorktreeChange::Delete { path } => {
                    let target = self.root.join(path.as_str());
                    match fs::remove_file(&target) {
                        Ok(()) => {
                            if let Some(parent) = target.parent() {
                                touched.insert(parent.to_path_buf());
                            }
                        }
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                        Err(error) => return Err(VrwError::Storage(error.into())),
                    }
                }
                WorktreeChange::Rename { from, to } => {
                    let source = self.root.join(from.as_str());
                    let target = self.root.join(to.as_str());
                    if let Some(parent) = target.parent() {
                        fs::create_dir_all(parent)?;
                    }
                    fs::rename(&source, &target)?;
                    if let Some(parent) = source.parent() {
                        touched.insert(parent.to_path_buf());
                    }
                    if let Some(parent) = target.parent() {
                        touched.insert(parent.to_path_buf());
                    }
                }
            }
        }
        for dir in touched {
            if dir.is_dir() {
                fsync_directory_with(&dir, self.policy.durability)?;
            }
        }
        Ok(())
    }

    fn require_privileged(&self, action: &str) -> Result<(), VrwError> {
        if self.actor.is_addon() {
            return Err(VrwError::CapabilityDenied(format!(
                "addon cannot perform {action} without a host-mediated capability"
            )));
        }
        Ok(())
    }
}

/// VRW instance for one repository.
#[derive(Debug)]
pub struct Vrw {
    root: PathBuf,
    metro_dir: PathBuf,
    policy: Policy,
    max_object_size: u32,
    lock_timeout: Duration,
}

impl Vrw {
    pub fn open_standard(
        repo_root: impl AsRef<Path>,
        policy: Policy,
        max_object_size: u32,
    ) -> Result<Self, VrwError> {
        Self::open_named(repo_root, ".metro", policy, max_object_size)
    }

    pub fn open_named(
        repo_root: impl AsRef<Path>,
        metro_name: &str,
        policy: Policy,
        max_object_size: u32,
    ) -> Result<Self, VrwError> {
        let root = repo_root.as_ref().to_path_buf();
        let metro_dir = root.join(metro_name);
        if !metro_dir.is_dir() {
            return Err(VrwError::Storage(StorageError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} is not a metro directory", metro_dir.display()),
            ))));
        }
        Ok(Self {
            root,
            metro_dir,
            policy,
            max_object_size,
            lock_timeout: Duration::from_secs(5),
        })
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn metro_dir(&self) -> &Path {
        &self.metro_dir
    }

    pub fn policy(&self) -> Policy {
        self.policy
    }

    pub fn set_policy(&mut self, policy: Policy) {
        self.policy = policy;
    }

    pub fn set_lock_timeout(&mut self, timeout: Duration) {
        self.lock_timeout = timeout;
    }

    /// Acquire one `scope` lock and hold it until the returned guard drops.
    pub fn lock(&self, scope: Scope) -> Result<HeldLocks, VrwError> {
        Ok(HeldLocks {
            _locks: vec![self.acquire(scope)?],
        })
    }

    /// Acquire line locks in a deterministic order.
    ///
    /// The caller must already hold the repo lock (for example via
    /// `lock(Scope::Repo)`) so the global repo -> line order is preserved.
    pub fn lock_lines(&self, lines: &[LineId]) -> Result<HeldLocks, VrwError> {
        let mut ids: Vec<LineId> = lines.to_vec();
        ids.sort_by_key(|left| *left.as_bytes());
        ids.dedup();
        let mut locks = Vec::with_capacity(ids.len());
        for id in ids {
            locks.push(self.acquire(Scope::Line(id))?);
        }
        Ok(HeldLocks { _locks: locks })
    }

    /// Run `f` while holding the lock for `scope`.
    pub fn transaction<T>(
        &self,
        scope: Scope,
        actor: Actor,
        f: impl FnOnce(&Tx<'_>) -> Result<T, VrwError>,
    ) -> Result<T, VrwError> {
        let lock = self.acquire(scope)?;
        let tx = self.make_tx(actor, Some(lock));
        f(&tx)
    }

    /// Run `f` while holding both the repo lock and `line`'s line lock.
    ///
    /// The repo lock is always acquired first so nested paths keep a single
    /// global order (repo -> line) and cannot deadlock against `gc`, which
    /// takes the repo lock before locking every line.
    pub fn transaction_repo_line<T>(
        &self,
        line: LineId,
        actor: Actor,
        f: impl FnOnce(&Tx<'_>) -> Result<T, VrwError>,
    ) -> Result<T, VrwError> {
        let _repo = self.acquire(Scope::Repo)?;
        let line_lock = self.acquire(Scope::Line(line))?;
        let tx = self.make_tx(actor, Some(line_lock));
        f(&tx)
    }

    fn acquire(&self, scope: Scope) -> Result<WriterLock, VrwError> {
        match scope {
            Scope::Repo => Ok(WriterLock::acquire_timeout(
                &self.metro_dir,
                self.lock_timeout,
            )?),
            Scope::Line(line) => {
                let path = self
                    .metro_dir
                    .join("locks")
                    .join("lines")
                    .join(format!("{}.lock", line.to_hex()));
                Ok(WriterLock::acquire_file(&path, self.lock_timeout)?)
            }
        }
    }

    fn make_tx(&self, actor: Actor, lock: Option<WriterLock>) -> Tx<'_> {
        Tx {
            root: &self.root,
            metro_dir: &self.metro_dir,
            policy: self.policy,
            actor,
            store: ObjectStore::with_durability(
                &self.metro_dir,
                self.max_object_size,
                self.policy.durability,
            ),
            pending: Mutex::new(BTreeSet::new()),
            _lock: lock,
        }
    }
}

impl From<std::io::Error> for VrwError {
    fn from(error: std::io::Error) -> Self {
        Self::Storage(error.into())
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
        let dir =
            std::env::temp_dir().join(format!("metro-vrw-{tag}-{}-{unique}", std::process::id()));
        fs::create_dir_all(dir.join(".metro")).unwrap();
        dir
    }

    #[test]
    fn validates_worktree_and_repo_paths() {
        assert!(RelPath::parse("src/a.txt").is_ok());
        assert!(RelPath::parse("../a").is_err());
        assert!(RelPath::parse("/a").is_err());
        assert!(RelPath::parse(".metro/a").is_err());
        assert!(RelPath::parse("CON").is_err());

        assert!(RepoPath::parse("index").is_ok());
        assert!(RepoPath::parse("refs/lines/x").is_ok());
        assert!(RepoPath::parse("objects/aa/bb").is_err());
        assert!(RepoPath::parse("locks/write.lock").is_err());
        assert!(RepoPath::parse("random.txt").is_err());
    }

    #[test]
    fn transaction_writes_and_reads_repo_files() {
        let dir = temp_dir("repo-file");
        let vrw = Vrw::open_standard(&dir, Policy::critical(), 1 << 20).unwrap();
        let path = RepoPath::parse("audit/vrw-test").unwrap();
        vrw.transaction(Scope::Repo, Actor::Core, |tx| {
            tx.write_repo_file(&path, b"hello")?;
            assert_eq!(
                tx.read_repo_file(&path)?.as_deref(),
                Some(b"hello".as_slice())
            );
            Ok(())
        })
        .unwrap();
        assert_eq!(
            fs::read(dir.join(".metro/audit/vrw-test")).unwrap(),
            b"hello"
        );
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn addon_cannot_write_repo_files() {
        let dir = temp_dir("addon");
        let vrw = Vrw::open_standard(&dir, Policy::critical(), 1 << 20).unwrap();
        let path = RepoPath::parse("audit/vrw-test").unwrap();
        let result = vrw.transaction(
            Scope::Repo,
            Actor::Addon(AddonIdentity {
                name: "x".to_owned(),
                version: "1.0.0".to_owned(),
                digest: "d".to_owned(),
                key_id: "k".to_owned(),
                session: "s".to_owned(),
            }),
            |tx| tx.write_repo_file(&path, b"no"),
        );
        assert!(matches!(result, Err(VrwError::CapabilityDenied(_))));
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn applies_worktree_changes() {
        let dir = temp_dir("worktree");
        let vrw = Vrw::open_standard(&dir, Policy::critical(), 1 << 20).unwrap();
        let path = RelPath::parse("a.txt").unwrap();
        vrw.transaction(Scope::Repo, Actor::Core, |tx| {
            tx.apply_worktree(&[WorktreeChange::Put {
                path,
                bytes: b"hello".to_vec(),
            }])
        })
        .unwrap();
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"hello");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn repo_line_transaction_writes_both_scopes() {
        let dir = temp_dir("repo-line");
        let vrw = Vrw::open_standard(&dir, Policy::critical(), 1 << 20).unwrap();
        let line = LineId::from_hex("01010101010101010101010101010101").unwrap();
        let repo_path = RepoPath::parse("audit/nested-test").unwrap();
        let worktree_path = RelPath::parse("a.txt").unwrap();
        vrw.transaction_repo_line(line, Actor::Core, |tx| {
            tx.write_repo_file(&repo_path, b"repo")?;
            tx.apply_worktree(&[WorktreeChange::Put {
                path: worktree_path.clone(),
                bytes: b"work".to_vec(),
            }])?;
            Ok(())
        })
        .unwrap();
        assert_eq!(
            fs::read(dir.join(".metro/audit/nested-test")).unwrap(),
            b"repo"
        );
        assert_eq!(fs::read(dir.join("a.txt")).unwrap(), b"work");
        fs::remove_dir_all(&dir).unwrap();
    }
}
