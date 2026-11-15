//! Sparse views (D22): which tracked paths are materialized in the worktree.
//!
//! A view never changes HEAD, the index or history. It only filters worktree
//! writes (checkout / reset / apply) and worktree-side status. Files outside a
//! view are "not materialized": they may stay on disk but are ignored by
//! `status`, and a view switch never deletes them.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::error::CoreError;
use crate::worktree;

pub const VIEWS_DIR: &str = "views";
pub const ACTIVE_FILE: &str = "view";
pub const VIEW_VERSION: u32 = 1;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct View {
    pub version: u32,
    pub name: String,
    pub paths: Vec<String>,
}

impl View {
    /// Build and validate a view. Paths are repo-relative, normalized and
    /// sorted; duplicates are removed and an empty set is rejected.
    pub fn new(name: &str, paths: &[String]) -> Result<Self, CoreError> {
        validate_name(name)?;
        let mut normalized = Vec::new();
        for path in paths {
            let trimmed = path.trim().trim_end_matches('/');
            let trimmed = trimmed.strip_prefix("./").unwrap_or(trimmed);
            let value = worktree::normalize_relative(trimmed)?;
            if value.is_empty() {
                return Err(CoreError::InvalidPath(path.clone()));
            }
            normalized.push(value);
        }
        normalized.sort();
        normalized.dedup();
        if normalized.is_empty() {
            return Err(CoreError::Config(
                "a view must contain at least one path".to_owned(),
            ));
        }
        Ok(Self {
            version: VIEW_VERSION,
            name: name.to_owned(),
            paths: normalized,
        })
    }

    /// True when `path` is the prefix itself or below it.
    pub fn matches(&self, path: &str) -> bool {
        self.paths
            .iter()
            .any(|prefix| path == prefix || path.starts_with(&format!("{prefix}/")))
    }
}

pub fn validate_name(name: &str) -> Result<(), CoreError> {
    if name.is_empty()
        || name.len() > 64
        || !name.bytes().all(|byte| {
            byte.is_ascii_alphanumeric() || byte == b'.' || byte == b'_' || byte == b'-'
        })
    {
        return Err(CoreError::Config(format!("invalid view name: {name}")));
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct ViewStore {
    metro_dir: PathBuf,
}

impl ViewStore {
    pub fn new(metro_dir: &Path) -> Self {
        Self {
            metro_dir: metro_dir.to_path_buf(),
        }
    }

    fn views_dir(&self) -> PathBuf {
        self.metro_dir.join(VIEWS_DIR)
    }

    fn view_path(&self, name: &str) -> PathBuf {
        self.views_dir().join(format!("{name}.toml"))
    }

    fn active_path(&self) -> PathBuf {
        self.metro_dir.join(ACTIVE_FILE)
    }

    pub fn list(&self) -> Result<Vec<String>, CoreError> {
        let mut names = Vec::new();
        let entries = match fs::read_dir(self.views_dir()) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(names),
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(stem) = name.strip_suffix(".toml") {
                names.push(stem.to_owned());
            }
        }
        names.sort();
        Ok(names)
    }

    pub fn read(&self, name: &str) -> Result<View, CoreError> {
        validate_name(name)?;
        let path = self.view_path(name);
        let text = fs::read_to_string(&path).map_err(|error| {
            CoreError::Config(format!(
                "view {name}: cannot read {}: {error}",
                path.display()
            ))
        })?;
        let view: View = toml::from_str(&text)
            .map_err(|error| CoreError::Config(format!("view {name}: {error}")))?;
        if view.version != VIEW_VERSION {
            return Err(CoreError::Config(format!(
                "view {name}: unsupported version {}",
                view.version
            )));
        }
        // Re-validate on read: a hand-edited view must not bypass the rules.
        View::new(&view.name, &view.paths)
    }

    pub fn write(&self, view: &View) -> Result<(), CoreError> {
        let checked = View::new(&view.name, &view.paths)?;
        fs::create_dir_all(self.views_dir())?;
        let text = toml::to_string_pretty(&checked)
            .map_err(|error| CoreError::Config(error.to_string()))?;
        metro_storage::atomic_write(&self.view_path(&checked.name), text.as_bytes())?;
        Ok(())
    }

    pub fn remove(&self, name: &str) -> Result<(), CoreError> {
        validate_name(name)?;
        if self.active()?.as_deref() == Some(name) {
            return Err(CoreError::Config(format!(
                "view {name} is active; run `metro view clear` first"
            )));
        }
        match fs::remove_file(self.view_path(name)) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(CoreError::Config(format!("unknown view: {name}")))
            }
            Err(error) => Err(error.into()),
        }
    }

    /// Name of the active view, if any.
    pub fn active(&self) -> Result<Option<String>, CoreError> {
        match fs::read_to_string(self.active_path()) {
            Ok(text) => {
                let name = text.trim();
                if name.is_empty() {
                    return Ok(None);
                }
                validate_name(name)?;
                Ok(Some(name.to_owned()))
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    pub fn set_active(&self, name: &str) -> Result<(), CoreError> {
        validate_name(name)?;
        fs::create_dir_all(&self.metro_dir)?;
        metro_storage::atomic_write(self.active_path().as_path(), format!("{name}\n").as_bytes())?;
        Ok(())
    }

    pub fn clear_active(&self) -> Result<(), CoreError> {
        match fs::remove_file(self.active_path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    /// Active view definition. A missing definition is an error: hiding files
    /// based on a broken view would be worse than failing loudly.
    pub fn active_view(&self) -> Result<Option<View>, CoreError> {
        match self.active()? {
            Some(name) => match self.read(&name) {
                Ok(view) => Ok(Some(view)),
                Err(_) => Err(CoreError::Config(format!(
                    "active view {name} is missing or unreadable; run `metro view clear`"
                ))),
            },
            None => Ok(None),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    fn temp_dir() -> PathBuf {
        let path = std::env::temp_dir().join(format!(
            "metro-view-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn matches_prefixes_and_files() {
        let view = View::new("v", &["src".to_owned(), "README.md".to_owned()]).unwrap();
        assert!(view.matches("src"));
        assert!(view.matches("src/main.rs"));
        assert!(!view.matches("src2/main.rs"));
        assert!(view.matches("README.md"));
        assert!(!view.matches("docs/README.md"));
    }

    #[test]
    fn normalizes_and_rejects_empty_or_unsafe_paths() {
        let view = View::new(
            "v",
            &["./src/".to_owned(), "src".to_owned(), "docs".to_owned()],
        )
        .unwrap();
        assert_eq!(view.paths, vec!["docs".to_owned(), "src".to_owned()]);
        assert!(View::new("v", &[]).is_err());
        assert!(View::new("v", &["../escape".to_owned()]).is_err());
        assert!(View::new("../bad", &["a".to_owned()]).is_err());
    }

    #[test]
    fn store_roundtrip_and_active_view() {
        let dir = temp_dir();
        let store = ViewStore::new(&dir);
        let view = View::new("docs", &["docs".to_owned()]).unwrap();
        store.write(&view).unwrap();
        assert_eq!(store.list().unwrap(), vec!["docs".to_owned()]);
        assert_eq!(store.read("docs").unwrap().paths, vec!["docs".to_owned()]);
        store.set_active("docs").unwrap();
        assert_eq!(store.active().unwrap(), Some("docs".to_owned()));
        assert!(
            store.remove("docs").is_err(),
            "active view must not be removed"
        );
        store.clear_active().unwrap();
        store.remove("docs").unwrap();
        assert!(store.list().unwrap().is_empty());
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn a_missing_active_view_is_an_error() {
        let dir = temp_dir();
        let store = ViewStore::new(&dir);
        store.set_active("ghost").unwrap();
        assert!(store.active_view().is_err());
        store.clear_active().unwrap();
        let _ = fs::remove_dir_all(dir);
    }
}
