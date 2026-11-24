//! Active addon sessions: GC roots and the read lease (M-1 / M-2).
//!
//! `metro addon run` holds a **shared** lock on `locks/addons.lock` for the
//! whole session and writes `addons/active/<session>.toml` with the line and
//! head it started from.
//!
//! `gc` takes the same lock **exclusively** before collecting roots. A running
//! session therefore blocks `gc` (fail closed) instead of letting it delete the
//! revision the addon is reading. Markers are also fed into the reachability
//! roots, so a crashed session's head survives at least the GC that cleans up
//! its marker. Unreadable markers refuse the whole GC.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metro_domain::{LineId, ObjectId};
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const ACTIVE_DIR: &str = "addons/active";
pub const LOCK_FILE: &str = "locks/addons.lock";

static SESSION_COUNTER: AtomicU64 = AtomicU64::new(0);

/// On-disk marker for one running addon.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRecord {
    pub session: String,
    pub name: String,
    pub version: String,
    /// Line id in hex (`b3:`-free form used by `LineId::to_hex`).
    pub line: String,
    /// Commit the session started from (`ObjectId::to_hex`).
    pub head: String,
    pub started_ns: i64,
    pub pid: u32,
}

impl SessionRecord {
    /// Validate and return the pinned head.
    pub fn head_id(&self) -> Result<ObjectId, CoreError> {
        ObjectId::from_hex(&self.head).map_err(|_| {
            CoreError::Config(format!(
                "addon session {}: invalid head {:?}",
                self.session, self.head
            ))
        })
    }

    /// Validate the line id (diagnostics only).
    pub fn line_id(&self) -> Result<LineId, CoreError> {
        LineId::from_hex(&self.line).map_err(|_| {
            CoreError::Config(format!(
                "addon session {}: invalid line {:?}",
                self.session, self.line
            ))
        })
    }
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0)
}

fn active_dir(metro_dir: &Path) -> PathBuf {
    metro_dir.join(ACTIVE_DIR)
}

fn lock_path(metro_dir: &Path) -> PathBuf {
    metro_dir.join(LOCK_FILE)
}

/// A running addon session. Dropping it removes the marker and releases the
/// shared lease.
pub struct ActiveSession {
    marker: PathBuf,
    _lock: metro_vrw::WriterLock,
}

impl ActiveSession {
    /// Take the shared lease and write the marker.
    ///
    /// `head` may be zero (unborn line); it is still recorded for diagnostics
    /// and contributes no root.
    pub fn begin(
        metro_dir: &Path,
        name: &str,
        version: &str,
        line: LineId,
        head: ObjectId,
    ) -> Result<Self, CoreError> {
        let lock =
            metro_vrw::WriterLock::acquire_shared_file(&lock_path(metro_dir), Duration::ZERO)
                .map_err(|error| {
                    match error {
            metro_storage::StorageError::LockBusy => CoreError::Config(
                "cannot start addon: gc holds the exclusive repository lock; retry when it finishes"
                    .to_owned(),
            ),
            other => other.into(),
        }
                })?;
        let counter = SESSION_COUNTER.fetch_add(1, Ordering::Relaxed);
        let session = format!("{}-{}-{counter}", std::process::id(), now_ns());
        let record = SessionRecord {
            session: session.clone(),
            name: name.to_owned(),
            version: version.to_owned(),
            line: line.to_hex(),
            head: head.to_hex(),
            started_ns: now_ns(),
            pid: std::process::id(),
        };
        let text = toml::to_string(&record)
            .map_err(|error| CoreError::Config(format!("addon session marker: {error}")))?;
        let dir = active_dir(metro_dir);
        let marker = dir.join(format!("{session}.toml"));
        metro_vrw::write_internal_file(&marker, text.as_bytes())?;
        Ok(Self {
            marker,
            _lock: lock,
        })
    }

    pub fn marker_path(&self) -> &Path {
        &self.marker
    }
}

impl Drop for ActiveSession {
    fn drop(&mut self) {
        let _ = metro_vrw::remove_file(&self.marker);
    }
}

/// Read every marker. Missing markers are ignored; malformed ones are an error
/// so `gc` fails closed.
pub fn read_markers(metro_dir: &Path) -> Result<Vec<SessionRecord>, CoreError> {
    let dir = active_dir(metro_dir);
    if !dir.is_dir() {
        return Ok(Vec::new());
    }
    let mut records = Vec::new();
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("toml") {
            continue;
        }
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            // A session that just exited may remove its marker between read_dir
            // and read_to_string.
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let record: SessionRecord = toml::from_str(&text).map_err(|error| {
            CoreError::Config(format!("addon session marker {}: {error}", path.display()))
        })?;
        // Validate while the marker is in hand so a corrupt head cannot be
        // silently skipped.
        record.head_id()?;
        record.line_id()?;
        records.push(record);
    }
    records.sort_by(|left, right| left.session.cmp(&right.session));
    Ok(records)
}

/// `(session, head)` pairs for the reachability roots.
pub fn roots(metro_dir: &Path) -> Result<Vec<(String, ObjectId)>, CoreError> {
    let mut out = Vec::new();
    for record in read_markers(metro_dir)? {
        let head = record.head_id()?;
        out.push((record.session, head));
    }
    Ok(out)
}

/// Take the exclusive GC lock. Fails closed while any addon session holds the
/// shared lease.
pub fn lock_for_gc(
    metro_dir: &Path,
    timeout: Duration,
) -> Result<metro_vrw::WriterLock, CoreError> {
    metro_vrw::WriterLock::acquire_file(&lock_path(metro_dir), timeout).map_err(|error| match error
    {
        metro_storage::StorageError::LockBusy => CoreError::Config(
            "gc refused: an addon session is running (shared read lease is held)".to_owned(),
        ),
        other => other.into(),
    })
}

/// Remove stale markers. The caller must hold the exclusive GC lock: with it,
/// no session can be starting, so every remaining marker is from a crash.
pub fn prune_stale(metro_dir: &Path) -> Result<usize, CoreError> {
    let dir = active_dir(metro_dir);
    if !dir.is_dir() {
        return Ok(0);
    }
    let mut removed = 0;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() {
            continue;
        }
        let path = entry.path();
        if path.extension().and_then(|value| value.to_str()) != Some("toml") {
            continue;
        }
        if path.is_file() {
            metro_vrw::remove_file(&path)?;
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-session-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn metro(&self) -> PathBuf {
            self.0.join(".metro")
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn writes_and_removes_the_marker_and_exposes_roots() {
        let dir = TestDir::new();
        let head = ObjectId::from_bytes([7; 32]);
        let session =
            ActiveSession::begin(&dir.metro(), "demo", "1.0.0", LineId::ZERO, head).unwrap();
        assert!(session.marker_path().is_file());

        let found = roots(&dir.metro()).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].1, head);

        let marker = session.marker_path().to_path_buf();
        drop(session);
        assert!(!marker.exists());
        assert!(roots(&dir.metro()).unwrap().is_empty());
    }

    #[test]
    fn malformed_markers_are_an_error() {
        let dir = TestDir::new();
        let active = active_dir(&dir.metro());
        fs::create_dir_all(&active).unwrap();
        fs::write(active.join("broken.toml"), "not = [valid").unwrap();
        assert!(read_markers(&dir.metro()).is_err());
    }

    #[test]
    fn prune_removes_every_marker() {
        let dir = TestDir::new();
        let active = active_dir(&dir.metro());
        fs::create_dir_all(&active).unwrap();
        let head = ObjectId::from_bytes([8; 32]).to_hex();
        for session in ["a", "b"] {
            fs::write(
                active.join(format!("{session}.toml")),
                format!(
                    "session = \"{session}\"\nname = \"demo\"\nversion = \"1.0.0\"\nline = \"{}\"\nhead = \"{head}\"\nstarted_ns = 0\npid = 1\n",
                    LineId::ZERO.to_hex()
                ),
            )
            .unwrap();
        }
        assert_eq!(prune_stale(&dir.metro()).unwrap(), 2);
        assert!(!active.join("a.toml").exists());
        assert!(!active.join("b.toml").exists());
    }
}
