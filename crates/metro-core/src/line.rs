use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use metro_domain::LineId;
use metro_vrw::atomic_write;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const CENTRAL_NAME: &str = "central";
pub const STATUS_OPEN: &str = "open";
pub const STATUS_CLOSED: &str = "closed";

/// Runtime metadata for one line. The ref is the authoritative head; this
/// file only carries naming and lifecycle state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LineMeta {
    pub id: String,
    pub name: String,
    pub status: String,
    pub created_ns: i64,
    pub parent: String,
    pub parent_line: String,
}

impl LineMeta {
    pub fn new(
        id: LineId,
        name: impl Into<String>,
        parent: impl Into<String>,
        parent_line: impl Into<String>,
        created_ns: i64,
    ) -> Self {
        Self {
            id: id.to_hex(),
            name: name.into(),
            status: STATUS_OPEN.to_owned(),
            created_ns,
            parent: parent.into(),
            parent_line: parent_line.into(),
        }
    }

    pub fn is_open(&self) -> bool {
        self.status == STATUS_OPEN
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstones {
    #[serde(default)]
    pub lines: BTreeMap<String, Tombstone>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tombstone {
    pub head: String,
    pub ended_ns: i64,
    #[serde(default)]
    pub reason: String,
    /// Line name at the time it ended. Missing in tombstones written before
    /// this field was added.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name: String,
}

#[derive(Clone, Debug)]
pub struct LineStore {
    metro_dir: PathBuf,
}

impl LineStore {
    pub fn new(metro_dir: &Path) -> Self {
        Self {
            metro_dir: metro_dir.to_path_buf(),
        }
    }

    pub fn lines_dir(&self) -> PathBuf {
        self.metro_dir.join("lines")
    }

    pub fn line_dir(&self, id: LineId) -> PathBuf {
        self.lines_dir().join(id.to_hex())
    }

    pub fn meta_path(&self, id: LineId) -> PathBuf {
        self.line_dir(id).join("line.toml")
    }

    pub fn current_path(&self) -> PathBuf {
        self.metro_dir.join("current")
    }

    pub fn current_next_path(&self) -> PathBuf {
        self.metro_dir.join("current.next")
    }

    pub fn tombstones_path(&self) -> PathBuf {
        self.metro_dir.join("tombstones.toml")
    }

    pub fn read_tombstones(&self) -> Result<Tombstones, CoreError> {
        let path = self.tombstones_path();
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Tombstones::default())
            }
            Err(error) => return Err(error.into()),
        };
        toml::from_str(&text).map_err(|error| CoreError::Config(error.to_string()))
    }

    pub fn write_tombstones(&self, tombstones: &Tombstones) -> Result<(), CoreError> {
        let text = toml::to_string_pretty(tombstones)
            .map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(&self.tombstones_path(), text.as_bytes())?;
        Ok(())
    }

    pub fn read(&self, id: LineId) -> Result<Option<LineMeta>, CoreError> {
        let path = self.meta_path(id);
        let text = match fs::read_to_string(&path) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let meta: LineMeta =
            toml::from_str(&text).map_err(|error| CoreError::Config(error.to_string()))?;
        Ok(Some(meta))
    }

    pub fn write(&self, meta: &LineMeta) -> Result<(), CoreError> {
        let id = LineId::from_hex(&meta.id).map_err(|_| CoreError::InvalidLineId)?;
        fs::create_dir_all(self.line_dir(id))?;
        let text =
            toml::to_string_pretty(meta).map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(&self.meta_path(id), text.as_bytes())?;
        Ok(())
    }

    pub fn remove_line_dir(&self, id: LineId) -> Result<(), CoreError> {
        let dir = self.line_dir(id);
        if dir.is_dir() {
            fs::remove_dir_all(dir)?;
        }
        Ok(())
    }

    /// All lines that have a `line.toml`, sorted by name.
    pub fn list(&self) -> Result<Vec<LineMeta>, CoreError> {
        let mut out = Vec::new();
        let dir = self.lines_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(out),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            if !entry.path().is_dir() {
                continue;
            }
            let id = match LineId::from_hex(&entry.file_name().to_string_lossy()) {
                Ok(id) => id,
                Err(_) => continue,
            };
            if let Some(meta) = self.read(id)? {
                out.push(meta);
            }
        }
        out.sort_by(|left, right| left.name.cmp(&right.name));
        Ok(out)
    }

    pub fn find_by_name(&self, name: &str) -> Result<Option<LineMeta>, CoreError> {
        Ok(self.list()?.into_iter().find(|meta| meta.name == name))
    }

    /// The current line, falling back to central for v0.1 repositories.
    pub fn current(&self, central: LineId) -> Result<LineId, CoreError> {
        let text = match fs::read_to_string(self.current_path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(central),
            Err(error) => return Err(error.into()),
        };
        let value = text.trim();
        if value.is_empty() {
            return Ok(central);
        }
        let id = LineId::from_hex(value).map_err(|_| CoreError::InvalidLineId)?;
        if id != central && self.read(id)?.is_none() {
            return Err(CoreError::LineNotFound(value.to_owned()));
        }
        Ok(id)
    }

    pub fn write_current(&self, id: LineId) -> Result<(), CoreError> {
        atomic_write(
            &self.current_path(),
            format!("{}\n", id.to_hex()).as_bytes(),
        )?;
        Ok(())
    }

    pub fn read_current_next(&self) -> Result<Option<LineId>, CoreError> {
        let text = match fs::read_to_string(self.current_next_path()) {
            Ok(text) => text,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let value = text.trim();
        if value.is_empty() {
            return Ok(None);
        }
        LineId::from_hex(value)
            .map(Some)
            .map_err(|_| CoreError::InvalidLineId)
    }

    pub fn write_current_next(&self, id: LineId) -> Result<(), CoreError> {
        atomic_write(
            &self.current_next_path(),
            format!("{}\n", id.to_hex()).as_bytes(),
        )?;
        Ok(())
    }

    pub fn remove_current_next(&self) -> Result<(), CoreError> {
        match fs::remove_file(self.current_next_path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Central's `line.toml`, creating an implicit one for v0.1 repositories.
    pub fn ensure_central(&self, central: LineId) -> Result<LineMeta, CoreError> {
        if let Some(meta) = self.read(central)? {
            return Ok(meta);
        }
        let meta = LineMeta::new(central, CENTRAL_NAME, "", "", 0);
        self.write(&meta)?;
        Ok(meta)
    }

    /// Resolve a name or 32-hex id to a line. The implicit central line is
    /// visible even when its `line.toml` does not exist yet.
    pub fn resolve(&self, spec: &str, central: LineId) -> Result<LineId, CoreError> {
        let value = spec.trim();
        if value.is_empty() {
            return Err(CoreError::LineNotFound(spec.to_owned()));
        }
        if let Ok(id) = LineId::from_hex(value) {
            if id == central || self.read(id)?.is_some() {
                return Ok(id);
            }
            return Err(CoreError::LineNotFound(value.to_owned()));
        }
        if value == CENTRAL_NAME {
            return Ok(central);
        }
        match self.find_by_name(value)? {
            Some(meta) => LineId::from_hex(&meta.id).map_err(|_| CoreError::InvalidLineId),
            None => Err(CoreError::LineNotFound(value.to_owned())),
        }
    }
}

/// Validate a line name: 1..=64 ASCII alnum / `.` / `_` / `-`, not `central`,
/// and not a 32-character lowercase hex string (which would shadow an id).
pub fn validate_name(name: &str) -> Result<(), CoreError> {
    if name.is_empty() || name.len() > 64 {
        return Err(CoreError::InvalidLineName(name.to_owned()));
    }
    if name == CENTRAL_NAME {
        return Err(CoreError::InvalidLineName(name.to_owned()));
    }
    if name.len() == 32
        && name
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(CoreError::InvalidLineName(name.to_owned()));
    }
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(CoreError::InvalidLineName(name.to_owned()));
    }
    if name.starts_with('.') || name.ends_with('.') {
        return Err(CoreError::InvalidLineName(name.to_owned()));
    }
    Ok(())
}

pub fn validate_tag_name(name: &str) -> Result<(), CoreError> {
    if name.is_empty()
        || name.len() > 64
        || name == "."
        || name == ".."
        || name.starts_with('.')
        || name.ends_with('.')
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'))
    {
        return Err(CoreError::InvalidTagName(name.to_owned()));
    }
    Ok(())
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
                "metro-line-test-{}-{}",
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

    fn id(byte: u8) -> LineId {
        LineId::from_bytes([byte; 16])
    }

    #[test]
    fn name_validation() {
        for name in ["feature", "a.b_c-d", "x1"] {
            validate_name(name).unwrap();
        }
        for name in [
            "",
            "central",
            ".hidden",
            "trail.",
            "a/b",
            "a b",
            "a:b",
            &"f".repeat(65),
        ] {
            assert!(validate_name(name).is_err(), "{name:?} should be rejected");
        }
        assert!(validate_name(&"a".repeat(32)).is_err());
    }

    #[test]
    fn current_falls_back_to_central() {
        let dir = TestDir::new();
        let store = LineStore::new(dir.0.as_path());
        assert_eq!(store.current(id(1)).unwrap(), id(1));
        store
            .write(&LineMeta::new(id(2), "other", "", "", 0))
            .unwrap();
        store.write_current(id(2)).unwrap();
        assert_eq!(store.current(id(1)).unwrap(), id(2));
    }

    #[test]
    fn implicit_central_is_visible_but_not_written() {
        let dir = TestDir::new();
        let store = LineStore::new(dir.0.as_path());
        assert_eq!(store.resolve("central", id(1)).unwrap(), id(1));
        assert!(store.read(id(1)).unwrap().is_none());
        let meta = store.ensure_central(id(1)).unwrap();
        assert_eq!(meta.name, "central");
        assert!(store.read(id(1)).unwrap().is_some());
    }

    #[test]
    fn missing_current_line_is_an_error() {
        let dir = TestDir::new();
        let store = LineStore::new(dir.0.as_path());
        store
            .write_current(LineId::from_hex(&"ab".repeat(16)).unwrap())
            .unwrap();
        assert!(store.current(id(1)).is_err());
    }
}
