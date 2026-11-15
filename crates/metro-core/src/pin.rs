//! Pinned objects (D22): named, immutable pointers that keep an object alive
//! across GC.
//!
//! A pin is metadata, not a ref: it never moves on fetch/pull/push and cannot
//! be updated in place (remove + add is explicit). Pins join the shared
//! reachability roots, so a pinned commit keeps its whole closure and a pinned
//! blob keeps itself.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use metro_domain::ObjectId;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const PINS_FILE: &str = "pins.toml";

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PinEntry {
    /// `ObjectId` hex.
    pub id: String,
    /// commit | tree | blob | chunklist (informational; GC follows the type).
    pub kind: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Pins {
    #[serde(default)]
    pub pin: BTreeMap<String, PinEntry>,
}

#[derive(Clone, Debug)]
pub struct PinStore {
    metro_dir: PathBuf,
}

impl PinStore {
    pub fn new(metro_dir: &Path) -> Self {
        Self {
            metro_dir: metro_dir.to_path_buf(),
        }
    }

    fn path(&self) -> PathBuf {
        self.metro_dir.join(PINS_FILE)
    }

    pub fn read_all(&self) -> Result<Pins, CoreError> {
        match fs::read_to_string(self.path()) {
            Ok(text) => toml::from_str(&text)
                .map_err(|error| CoreError::Config(format!("{PINS_FILE}: {error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Pins::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn write_all(&self, pins: &Pins) -> Result<(), CoreError> {
        let text =
            toml::to_string_pretty(pins).map_err(|error| CoreError::Config(error.to_string()))?;
        metro_storage::atomic_write(&self.path(), text.as_bytes())?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<(String, PinEntry)>, CoreError> {
        Ok(self.read_all()?.pin.into_iter().collect())
    }

    pub fn get(&self, name: &str) -> Result<PinEntry, CoreError> {
        self.read_all()?
            .pin
            .get(name)
            .cloned()
            .ok_or_else(|| CoreError::Config(format!("unknown pin: {name}")))
    }

    pub fn add(&self, name: &str, id: ObjectId, kind: &str) -> Result<PinEntry, CoreError> {
        validate_name(name)?;
        let mut pins = self.read_all()?;
        if pins.pin.contains_key(name) {
            return Err(CoreError::Config(format!(
                "pin {name} already exists; pins are immutable (remove it first)"
            )));
        }
        let entry = PinEntry {
            id: id.to_hex(),
            kind: kind.to_owned(),
        };
        pins.pin.insert(name.to_owned(), entry.clone());
        self.write_all(&pins)?;
        Ok(entry)
    }

    pub fn remove(&self, name: &str) -> Result<(), CoreError> {
        let mut pins = self.read_all()?;
        if pins.pin.remove(name).is_none() {
            return Err(CoreError::Config(format!("unknown pin: {name}")));
        }
        self.write_all(&pins)
    }

    /// `(name, id)` pairs for the reachability roots.
    pub fn ids(&self) -> Result<Vec<(String, ObjectId)>, CoreError> {
        let mut out = Vec::new();
        for (name, entry) in self.list()? {
            let id = ObjectId::from_hex(&entry.id).map_err(|_| {
                CoreError::Config(format!("pin {name}: invalid object id {}", entry.id))
            })?;
            out.push((name, id));
        }
        Ok(out)
    }
}

pub fn validate_name(name: &str) -> Result<(), CoreError> {
    if name.is_empty()
        || name.len() > 64
        || !name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'_' || byte == b'-'
        })
    {
        return Err(CoreError::Config(format!("invalid pin name: {name}")));
    }
    Ok(())
}

pub fn kind_name(object_type: metro_domain::ObjectType) -> &'static str {
    match object_type {
        metro_domain::ObjectType::Commit => "commit",
        metro_domain::ObjectType::Tree => "tree",
        metro_domain::ObjectType::Blob => "blob",
        metro_domain::ObjectType::ChunkList => "chunklist",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "metro-pin-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn adds_lists_and_removes_immutably() {
        let dir = temp_dir();
        let store = PinStore::new(&dir);
        let id = ObjectId::from_bytes([3; 32]);
        store.add("base", id, "commit").unwrap();
        assert_eq!(store.list().unwrap().len(), 1);
        assert!(
            store.add("base", id, "commit").is_err(),
            "pins are immutable"
        );
        assert_eq!(store.ids().unwrap(), vec![("base".to_owned(), id)]);
        store.remove("base").unwrap();
        assert!(store.list().unwrap().is_empty());
        assert!(store.remove("base").is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
