//! Loose-object write/read integration tests (moved from `metro-storage`).
//!
//! `metro-storage` is read-only since V5: these tests seed objects through the
//! real write path (`metro-vrw::object`) and then verify the read side.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use metro_domain::{
    Blob, Commit, FileMode, Identity, LineId, Object, ObjectId, ObjectType, Tree, TreeEntry,
    TreeEntryKind,
};
use metro_storage::{ObjectStore, StorageError};

/// Test-only shim: production writes go through `metro-vrw`.
trait StoreWriteExt {
    fn write(&self, object: &Object) -> Result<ObjectId, StorageError>;
}

impl StoreWriteExt for ObjectStore {
    fn write(&self, object: &Object) -> Result<ObjectId, StorageError> {
        metro_vrw::object::write_object(self, object)
    }
}

static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "metro-storage-test-{}-{}",
            std::process::id(),
            TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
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

fn store(dir: &TestDir, max: u32) -> ObjectStore {
    ObjectStore::new(dir.path().join(".metro"), max)
}

fn empty_blob() -> Object {
    Object::Blob(Blob::new(Vec::new()))
}

fn hello_blob() -> Object {
    Object::Blob(Blob::new(b"hello\n".to_vec()))
}

fn hello_tree() -> Object {
    let hello =
        ObjectId::from_hex("b3:5ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc")
            .unwrap();
    let entry = TreeEntry::new("hello.txt", FileMode::Regular, TreeEntryKind::Blob, hello).unwrap();
    Object::Tree(Tree::new(vec![entry]).unwrap())
}

fn test_commit() -> Object {
    let tree =
        ObjectId::from_hex("b3:e3559d2789346e3fd0809d4c747c331d40139d6b2d9b11edaa0178e1127a7bb2")
            .unwrap();
    let identity = Identity::new("Test", "test@example.com", 0, 0);
    Object::Commit(
        Commit::new(
            Vec::new(),
            tree,
            identity.clone(),
            identity,
            "test\n",
            LineId::ZERO,
        )
        .unwrap(),
    )
}

#[test]
fn writes_and_reads_all_object_types() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    for object in [empty_blob(), hello_blob(), hello_tree(), test_commit()] {
        let id = store.write(&object).unwrap();
        assert!(store.exists(id));
        assert_eq!(store.read(id).unwrap(), object);
        store.verify(id).unwrap();
    }
    let temp_entries = fs::read_dir(dir.path().join(".metro/objects/tmp"))
        .unwrap()
        .count();
    assert_eq!(temp_entries, 0);
}

#[test]
fn idempotent_write() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    let first = store.write(&hello_blob()).unwrap();
    let second = store.write(&hello_blob()).unwrap();
    assert_eq!(first, second);
}

#[test]
fn detects_corruption() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    let id = store.write(&hello_blob()).unwrap();
    let path = store.object_path(id);
    let mut bytes = fs::read(&path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    fs::write(&path, bytes).unwrap();
    assert!(matches!(
        store.read(id),
        Err(StorageError::CorruptObject(_)) | Err(StorageError::Format(_))
    ));
}

#[test]
fn missing_object_is_reported() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    assert!(matches!(
        store.read(ObjectId::ZERO),
        Err(StorageError::ObjectNotFound(_))
    ));
}

#[test]
fn rejects_payload_over_limit() {
    let dir = TestDir::new();
    let store = store(&dir, 1);
    assert!(matches!(
        store.write(&hello_blob()),
        Err(StorageError::PayloadTooLarge { .. })
    ));
}

#[test]
fn lists_objects_and_temp_files() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    let hello = store.write(&hello_blob()).unwrap();
    let empty = store.write(&empty_blob()).unwrap();
    let mut ids = store.list_object_ids().unwrap();
    ids.sort();
    let mut expected = vec![hello, empty];
    expected.sort();
    assert_eq!(ids, expected);

    let temp = dir.path().join(".metro/objects/tmp/leftover.tmp");
    fs::write(&temp, b"x").unwrap();
    let temps = store.list_temp_files().unwrap();
    assert_eq!(temps, vec![temp]);
}

#[test]
fn reads_packed_objects_when_loose_is_gone() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    let id = store.write(&hello_blob()).unwrap();
    let raw = fs::read(store.object_path(id)).unwrap();
    let written =
        metro_vrw::pack::write_pack(&store.packs_dir(), &[id], |_| Ok(raw.clone())).unwrap();
    fs::remove_file(store.object_path(id)).unwrap();
    store.reload_packs().unwrap();
    assert!(store.exists(id));
    assert_eq!(store.object_type(id).unwrap(), ObjectType::Blob);
    assert_eq!(store.read(id).unwrap(), hello_blob());
    assert_eq!(store.list_object_ids().unwrap(), vec![id]);
    assert_eq!(store.pack_summary().unwrap(), (1, 1));
    assert!(written.pack_path.is_file());
    assert!(store.verify_packs().unwrap().is_empty());
}

#[test]
fn reloads_packs_when_they_appear_after_a_miss() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    let id = store.write(&hello_blob()).unwrap();
    let raw = fs::read(store.object_path(id)).unwrap();
    fs::remove_file(store.object_path(id)).unwrap();
    // The first miss caches an empty pack set.
    assert!(matches!(
        store.read(id),
        Err(StorageError::ObjectNotFound(_))
    ));
    metro_vrw::pack::write_pack(&store.packs_dir(), &[id], |_| Ok(raw.clone())).unwrap();
    assert_eq!(store.read(id).unwrap(), hello_blob());
}

#[test]
fn loose_copy_wins_over_a_pack_copy() {
    let dir = TestDir::new();
    let store = store(&dir, 1 << 20);
    let id = store.write(&hello_blob()).unwrap();
    let raw = fs::read(store.object_path(id)).unwrap();
    let written =
        metro_vrw::pack::write_pack(&store.packs_dir(), &[id], |_| Ok(raw.clone())).unwrap();
    store.reload_packs().unwrap();
    // Corrupt the pack and drop the loose copy: reads must fail. Before
    // dropping the loose copy the same read succeeds, which shows the loose
    // object was preferred.
    let mut bytes = fs::read(&written.pack_path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    fs::write(&written.pack_path, bytes).unwrap();
    store.reload_packs().unwrap();
    assert_eq!(store.read(id).unwrap(), hello_blob());

    fs::remove_file(store.object_path(id)).unwrap();
    assert!(store.read(id).is_err());
}

#[test]
fn atomic_write_replaces_existing_file() {
    let dir = TestDir::new();
    let path = dir.path().join("config.toml");
    metro_vrw::atomic_write(&path, b"first").unwrap();
    metro_vrw::atomic_write(&path, b"second").unwrap();
    assert_eq!(fs::read(&path).unwrap(), b"second");
}

#[test]
fn atomic_replace_moves_file() {
    let dir = TestDir::new();
    let source = dir.path().join("source");
    let destination = dir.path().join("destination");
    fs::write(&source, b"next").unwrap();
    metro_vrw::atomic_replace(&source, &destination).unwrap();
    assert!(!source.exists());
    assert_eq!(fs::read(&destination).unwrap(), b"next");
}

#[test]
fn writer_lock_is_exclusive_and_persistent() {
    let dir = TestDir::new();
    let metro = dir.path().join(".metro");
    let first = metro_vrw::WriterLock::acquire(&metro).unwrap();
    assert!(matches!(
        metro_vrw::WriterLock::acquire(&metro),
        Err(StorageError::LockBusy)
    ));
    drop(first);
    assert!(metro.join("locks/write.lock").is_file());
    let _second = metro_vrw::WriterLock::acquire(&metro).unwrap();
}
