//! Content-addressed cache for addon packages (D23 P3).
//!
//! Layout:
//!
//! ```text
//! .metro/cache/addons/index.toml
//! .metro/cache/addons/<archive-digest>/
//! ```
//!
//! The cache is not an installation registry. Entries are disposable and are
//! always verified by the caller before execution. This module owns storage,
//! version selection, LRU accounting and eviction only.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use metro_package::manifest::validate_name;
use metro_package::Package;
use metro_storage::atomic_write;
use semver::Version;
use serde::{Deserialize, Serialize};

use crate::error::CoreError;

pub const CACHE_DIR: &str = "cache/addons";
pub const INDEX_FILE: &str = "cache/addons/index.toml";
pub const DEFAULT_MAX_BYTES: u64 = 256 * 1024 * 1024;

fn cache_error(message: impl Into<String>) -> CoreError {
    CoreError::Config(format!("addon cache: {}", message.into()))
}

fn now_ns() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos().min(i64::MAX as u128) as i64)
        .unwrap_or(0)
}

fn validate_hex(value: &str, bytes: usize, what: &str) -> Result<(), CoreError> {
    if value.len() != bytes * 2
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
    {
        return Err(cache_error(format!(
            "{what} must be {} lowercase hex characters",
            bytes * 2
        )));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CachedAddon {
    pub name: String,
    pub version: String,
    /// BLAKE3 of the complete `.maps` archive.
    pub archive_digest: String,
    /// BLAKE3 of the canonical tar body.
    pub tar_digest: String,
    pub key_id: String,
    pub signature: String,
    pub source: String,
    pub cached_ns: i64,
    pub last_used_ns: i64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedAddonView {
    pub entry: CachedAddon,
    pub path: PathBuf,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheIndex {
    #[serde(default)]
    addons: BTreeMap<String, CachedAddon>,
}

/// Metadata supplied by the installer after signature/trust verification.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CacheMetadata {
    pub archive_digest: String,
    pub tar_digest: String,
    pub key_id: String,
    pub signature: String,
    pub source: String,
}

#[derive(Clone, Debug)]
pub struct AddonCache {
    root: PathBuf,
    index_path: PathBuf,
    max_bytes: u64,
}

impl AddonCache {
    pub fn new(metro_dir: &Path, max_bytes: u64) -> Self {
        let root = metro_dir.join(CACHE_DIR);
        let index_path = metro_dir.join(INDEX_FILE);
        Self {
            root,
            index_path,
            max_bytes,
        }
    }

    pub fn with_default_size(metro_dir: &Path) -> Self {
        Self::new(metro_dir, DEFAULT_MAX_BYTES)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn max_bytes(&self) -> u64 {
        self.max_bytes
    }

    pub fn set_max_bytes(&mut self, max_bytes: u64) {
        self.max_bytes = max_bytes;
    }

    fn load_index(&self) -> Result<CacheIndex, CoreError> {
        match fs::read_to_string(&self.index_path) {
            Ok(text) => {
                let index: CacheIndex = toml::from_str(&text)
                    .map_err(|error| cache_error(format!("index.toml: {error}")))?;
                for (digest, entry) in &index.addons {
                    validate_hex(digest, 32, "cache digest")?;
                    validate_name(&entry.name).map_err(|error| cache_error(error.to_string()))?;
                    Version::parse(&entry.version)
                        .map_err(|error| cache_error(format!("version: {error}")))?;
                    validate_hex(&entry.tar_digest, 32, "tar digest")?;
                    validate_hex(&entry.key_id, 8, "key id")?;
                    validate_hex(&entry.signature, 64, "signature")?;
                }
                Ok(index)
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(CacheIndex::default()),
            Err(error) => Err(error.into()),
        }
    }

    fn write_index(&self, index: &CacheIndex) -> Result<(), CoreError> {
        let text = toml::to_string_pretty(index)
            .map_err(|error| cache_error(format!("index.toml: {error}")))?;
        atomic_write(&self.index_path, text.as_bytes())?;
        Ok(())
    }

    pub fn list(&self) -> Result<Vec<CachedAddon>, CoreError> {
        Ok(self.load_index()?.addons.into_values().collect())
    }

    /// Resolve `name` and an optional exact version. Without a version the
    /// highest cached semver is returned. A duplicate name/version cannot
    /// exist because `store` replaces it.
    pub fn get(
        &self,
        name: &str,
        version: Option<&str>,
    ) -> Result<Option<CachedAddonView>, CoreError> {
        validate_name(name).map_err(|error| cache_error(error.to_string()))?;
        let index = self.load_index()?;
        let mut selected: Option<CachedAddon> = None;
        for entry in index.addons.values().filter(|entry| entry.name == name) {
            if let Some(version) = version {
                let parsed = Version::parse(version)
                    .map_err(|error| cache_error(format!("version: {error}")))?;
                if Version::parse(&entry.version).ok().as_ref() != Some(&parsed) {
                    continue;
                }
            }
            let replace = match &selected {
                None => true,
                Some(current) => Version::parse(&entry.version)
                    .ok()
                    .zip(Version::parse(&current.version).ok())
                    .map(|(left, right)| left > right)
                    .unwrap_or(false),
            };
            if replace {
                selected = Some(entry.clone());
            }
        }
        Ok(selected.map(|entry| CachedAddonView {
            path: self.root.join(&entry.archive_digest),
            entry,
        }))
    }

    /// Store an extracted package under its archive digest. Existing entries
    /// for the same name/version are replaced, which is the `reflash`
    /// replacement path for an identical version.
    pub fn store(
        &self,
        package: &Package,
        metadata: &CacheMetadata,
    ) -> Result<CachedAddonView, CoreError> {
        let name = package.manifest.package.name.clone();
        let version = Version::parse(&package.manifest.package.version)
            .map_err(|error| cache_error(format!("version: {error}")))?
            .to_string();
        validate_name(&name).map_err(|error| cache_error(error.to_string()))?;
        validate_hex(&metadata.archive_digest, 32, "archive digest")?;
        validate_hex(&metadata.tar_digest, 32, "tar digest")?;
        validate_hex(&metadata.key_id, 8, "key id")?;
        validate_hex(&metadata.signature, 64, "signature")?;

        fs::create_dir_all(&self.root)?;
        let mut index = self.load_index()?;

        // One cache entry per name@version: replacing an identical version
        // (reflash) must not leave multiple digests for the same version.
        let stale: Vec<String> = index
            .addons
            .iter()
            .filter(|(_, entry)| {
                entry.name == name
                    && Version::parse(&entry.version)
                        .ok()
                        .map(|value| value.to_string())
                        == Some(version.clone())
                    && entry.archive_digest != metadata.archive_digest
            })
            .map(|(digest, _)| digest.clone())
            .collect();
        for digest in stale {
            self.remove_entry(&mut index, &digest)?;
        }

        let final_dir = self.root.join(&metadata.archive_digest);
        if !final_dir.exists() {
            let staging = self.create_staging()?;
            let extracted = package.extract(&staging);
            if let Err(error) = extracted {
                let _ = fs::remove_dir_all(&staging);
                return Err(cache_error(error.to_string()));
            }
            fs::rename(&staging, &final_dir)?;
        }

        let cached_ns = index
            .addons
            .get(&metadata.archive_digest)
            .map(|entry| entry.cached_ns)
            .unwrap_or_else(now_ns);
        let entry = CachedAddon {
            name,
            version,
            archive_digest: metadata.archive_digest.clone(),
            tar_digest: metadata.tar_digest.clone(),
            key_id: metadata.key_id.clone(),
            signature: metadata.signature.clone(),
            source: metadata.source.clone(),
            cached_ns,
            last_used_ns: now_ns(),
        };
        index
            .addons
            .insert(metadata.archive_digest.clone(), entry.clone());
        self.write_index(&index)?;
        self.prune()?;

        if !final_dir.exists() {
            return Err(cache_error(
                "the stored package was evicted by the cache size limit",
            ));
        }
        Ok(CachedAddonView {
            entry,
            path: final_dir,
        })
    }

    pub fn touch(&self, archive_digest: &str) -> Result<(), CoreError> {
        let mut index = self.load_index()?;
        let entry = index
            .addons
            .get_mut(archive_digest)
            .ok_or_else(|| cache_error(format!("cache entry not found: {archive_digest}")))?;
        entry.last_used_ns = now_ns();
        self.write_index(&index)
    }

    pub fn unload(&self, archive_digest: &str) -> Result<(), CoreError> {
        validate_hex(archive_digest, 32, "cache digest")?;
        let mut index = self.load_index()?;
        self.remove_entry(&mut index, archive_digest)?;
        self.write_index(&index)
    }

    pub fn unload_name(&self, name: &str, version: Option<&str>) -> Result<usize, CoreError> {
        let Some(view) = self.get(name, version)? else {
            return Ok(0);
        };
        self.unload(&view.entry.archive_digest)?;
        Ok(1)
    }

    pub fn clear(&self) -> Result<(), CoreError> {
        let mut index = self.load_index()?;
        let digests: Vec<String> = index.addons.keys().cloned().collect();
        for digest in digests {
            self.remove_entry(&mut index, &digest)?;
        }
        self.write_index(&index)
    }

    /// Remove least-recently-used entries until the total size fits.
    /// Ties are broken by `cached_ns`, then archive digest.
    pub fn prune(&self) -> Result<usize, CoreError> {
        let mut index = self.load_index()?;
        let mut sizes = BTreeMap::new();
        let mut total: u64 = 0;
        for digest in index.addons.keys() {
            let path = self.root.join(digest);
            let size = if path.exists() { dir_size(&path)? } else { 0 };
            total = total.saturating_add(size);
            sizes.insert(digest.clone(), size);
        }
        if total <= self.max_bytes {
            return Ok(0);
        }
        let mut order: Vec<(String, i64, i64)> = index
            .addons
            .iter()
            .map(|(digest, entry)| (digest.clone(), entry.last_used_ns, entry.cached_ns))
            .collect();
        order.sort_by(|left, right| {
            left.1
                .cmp(&right.1)
                .then(left.2.cmp(&right.2))
                .then(left.0.cmp(&right.0))
        });
        let mut removed = 0;
        for (digest, _, _) in order {
            if total <= self.max_bytes {
                break;
            }
            total = total.saturating_sub(sizes.get(&digest).copied().unwrap_or(0));
            self.remove_entry(&mut index, &digest)?;
            removed += 1;
        }
        self.write_index(&index)?;
        Ok(removed)
    }

    fn remove_entry(&self, index: &mut CacheIndex, digest: &str) -> Result<(), CoreError> {
        validate_hex(digest, 32, "cache digest")?;
        index.addons.remove(digest);
        let path = self.root.join(digest);
        match fs::symlink_metadata(&path) {
            Ok(metadata) => {
                if !metadata.is_dir() || metadata.file_type().is_symlink() {
                    return Err(cache_error(format!(
                        "refusing to remove non-directory cache path {}",
                        path.display()
                    )));
                }
                fs::remove_dir_all(path)?;
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        Ok(())
    }

    fn create_staging(&self) -> Result<PathBuf, CoreError> {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let staging = self.root.join(".staging");
        fs::create_dir_all(&staging)?;
        for _ in 0..100 {
            let path = staging.join(format!(
                "{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            match fs::create_dir(&path) {
                Ok(()) => return Ok(path),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
        Err(cache_error("cannot allocate a cache staging directory"))
    }
}

fn dir_size(path: &Path) -> Result<u64, CoreError> {
    let mut total: u64 = 0;
    let entries = fs::read_dir(path)?;
    for entry in entries {
        let entry = entry?;
        let file_type = entry.file_type()?;
        if file_type.is_symlink() {
            return Err(cache_error(format!(
                "cache contains a symlink: {}",
                entry.path().display()
            )));
        }
        if file_type.is_dir() {
            total = total.saturating_add(dir_size(&entry.path())?);
        } else if file_type.is_file() {
            total = total.saturating_add(entry.metadata()?.len());
        } else {
            return Err(cache_error(format!(
                "cache contains a special file: {}",
                entry.path().display()
            )));
        }
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use super::*;
    use metro_package::{Manifest, PackageReader, PackageWriter, SignatureBlock};

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            static COUNTER: AtomicU64 = AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "metro-addon-cache-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }

        fn path(&self) -> &Path {
            &self.0
        }
    }

    impl Drop for TestDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn package(name: &str, version: &str, content: &[u8]) -> Vec<u8> {
        let manifest = Manifest::parse(&format!(
            "manifest = 1\n[package]\nname = \"{name}\"\nversion = \"{version}\"\n"
        ))
        .unwrap();
        let mut writer = PackageWriter::new(manifest).unwrap();
        writer.add_file("a.txt", content).unwrap();
        writer
            .write(SignatureBlock::new([7u8; 8], [9u8; 64]))
            .unwrap()
    }

    fn parsed(bytes: &[u8]) -> Package {
        PackageReader::read(bytes).unwrap()
    }

    fn metadata(digest: &str) -> CacheMetadata {
        CacheMetadata {
            archive_digest: digest.to_owned(),
            tar_digest: "11".repeat(32),
            key_id: "22".repeat(8),
            signature: "33".repeat(64),
            source: "test".to_owned(),
        }
    }

    #[test]
    fn stores_resolves_and_replaces_versions() {
        let dir = TestDir::new();
        let cache = AddonCache::new(dir.path(), 1024 * 1024);
        let first = package("demo", "1.0.0", b"one");
        let view = cache
            .store(&parsed(&first), &metadata(&"aa".repeat(32)))
            .unwrap();
        assert_eq!(fs::read(view.path.join("a.txt")).unwrap(), b"one");
        assert_eq!(
            cache.get("demo", None).unwrap().unwrap().entry.version,
            "1.0.0"
        );
        assert_eq!(
            cache
                .get("demo", Some("1.0.0"))
                .unwrap()
                .unwrap()
                .entry
                .version,
            "1.0.0"
        );

        let second = package("demo", "2.0.0", b"two");
        cache
            .store(&parsed(&second), &metadata(&"bb".repeat(32)))
            .unwrap();
        assert_eq!(
            cache.get("demo", None).unwrap().unwrap().entry.version,
            "2.0.0"
        );
        assert_eq!(
            cache
                .get("demo", Some("1.0.0"))
                .unwrap()
                .unwrap()
                .entry
                .version,
            "1.0.0"
        );

        let replacement = package("demo", "2.0.0", b"two-new");
        cache
            .store(&parsed(&replacement), &metadata(&"cc".repeat(32)))
            .unwrap();
        assert_eq!(cache.list().unwrap().len(), 2);
        assert!(!dir.path().join(CACHE_DIR).join("bb".repeat(32)).exists());
        assert_eq!(
            fs::read(
                cache
                    .get("demo", Some("2.0.0"))
                    .unwrap()
                    .unwrap()
                    .path
                    .join("a.txt")
            )
            .unwrap(),
            b"two-new"
        );
    }

    #[test]
    fn lru_prune_prefers_last_used_then_oldest_cached() {
        let dir = TestDir::new();
        let cache = AddonCache::new(dir.path(), 1024 * 1024);
        let first = package("demo", "1.0.0", &[1u8; 1024]);
        let second = package("other", "1.0.0", &[2u8; 1024]);
        let first_view = cache
            .store(&parsed(&first), &metadata(&"aa".repeat(32)))
            .unwrap();
        cache
            .store(&parsed(&second), &metadata(&"bb".repeat(32)))
            .unwrap();
        cache.touch(&first_view.entry.archive_digest).unwrap();
        let mut small = cache.clone();
        small.set_max_bytes(2048);
        let removed = small.prune().unwrap();
        assert!(removed >= 1);
        assert!(small.get("demo", None).unwrap().is_some());
        assert!(small.get("other", None).unwrap().is_none());
    }

    #[test]
    fn unload_and_clear_remove_registry_entries() {
        let dir = TestDir::new();
        let cache = AddonCache::new(dir.path(), 1024 * 1024);
        let bytes = package("demo", "1.0.0", b"one");
        let view = cache
            .store(&parsed(&bytes), &metadata(&"aa".repeat(32)))
            .unwrap();
        assert_eq!(cache.unload_name("demo", None).unwrap(), 1);
        assert!(cache.list().unwrap().is_empty());
        assert!(!view.path.exists());

        let bytes = package("demo", "1.0.0", b"one");
        cache
            .store(&parsed(&bytes), &metadata(&"bb".repeat(32)))
            .unwrap();
        cache.clear().unwrap();
        assert!(cache.list().unwrap().is_empty());
    }

    #[test]
    fn rejects_invalid_digests_and_paths() {
        let dir = TestDir::new();
        let cache = AddonCache::new(dir.path(), 1024 * 1024);
        let bytes = package("demo", "1.0.0", b"one");
        assert!(cache
            .store(&parsed(&bytes), &metadata("../escape"))
            .is_err());
        assert!(cache.get("../escape", None).is_err());
        assert!(cache.unload("../escape").is_err());
    }
}
