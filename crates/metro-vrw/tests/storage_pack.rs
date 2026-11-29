//! Pack write/read integration tests (moved from `metro-storage`).
//!
//! Pack publishing lives in `metro-vrw` since V5; the read side stays in
//! `metro-storage`. These tests exercise both halves together.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use metro_domain::{Blob, Object, ObjectId, ObjectType};
use metro_storage::pack::*;
use metro_storage::{ObjectStore, StorageError};

const PACK_HEADER_LEN: u64 = (PACK_MAGIC.len() + 4 + 4) as u64;

/// Test-only shim: production writes go through `metro-vrw`.
trait StoreWriteExt {
    fn write(&self, object: &Object) -> Result<ObjectId, StorageError>;
}

impl StoreWriteExt for ObjectStore {
    fn write(&self, object: &Object) -> Result<ObjectId, StorageError> {
        metro_vrw::object::write_object(self, object)
    }
}

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "metro-pack-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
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

fn store(dir: &TestDir) -> ObjectStore {
    ObjectStore::new(dir.path().join(".metro"), 1 << 20)
}

fn blobs(store: &ObjectStore, count: usize) -> Vec<ObjectId> {
    blobs_named(store, "blob", count)
}

fn blobs_named(store: &ObjectStore, prefix: &str, count: usize) -> Vec<ObjectId> {
    (0..count)
        .map(|index| {
            store
                .write(&Object::Blob(Blob::new(
                    format!("{prefix} {index}\n").into_bytes(),
                )))
                .unwrap()
        })
        .collect()
}

fn loose_bytes(store: &ObjectStore, id: ObjectId) -> Vec<u8> {
    fs::read(store.object_path(id)).unwrap()
}

fn write(store: &ObjectStore, ids: &[ObjectId]) -> metro_vrw::pack::WrittenPack {
    metro_vrw::pack::write_pack(&store.packs_dir(), ids, |id| {
        Ok(fs::read(store.object_path(id))?)
    })
    .unwrap()
}

#[test]
fn pack_index_v1_and_v2_roundtrip() {
    let id = ObjectId::from_bytes([1u8; 32]);
    let base = ObjectId::from_bytes([2u8; 32]);
    let v1 = PackIndex {
        version: INDEX_VERSION_V1,
        pack_checksum: [3u8; CHECKSUM_LEN],
        entries: vec![PackEntry {
            id,
            offset: PACK_HEADER_LEN,
            stored_len: 100,
            object_type: ObjectType::Blob,
            object_version: 1,
            payload_len: 90,
            flags: 0,
            base_id: ObjectId::ZERO,
        }],
    };
    let decoded = PackIndex::decode(&v1.encode(), 10_000).unwrap();
    assert_eq!(decoded, v1);

    let v2 = PackIndex {
        version: INDEX_VERSION_V2,
        pack_checksum: [3u8; CHECKSUM_LEN],
        entries: vec![PackEntry {
            id,
            offset: PACK_HEADER_LEN,
            stored_len: 100,
            object_type: ObjectType::Blob,
            object_version: 1,
            payload_len: 90,
            flags: FLAG_DELTA,
            base_id: base,
        }],
    };
    let decoded = PackIndex::decode(&v2.encode(), 10_000).unwrap();
    assert_eq!(decoded, v2);
    assert!(decoded.entries[0].is_delta());
    assert_eq!(decoded.entries[0].base_id, base);
}

#[test]
fn delta_pack_v2_roundtrips_and_uses_a_delta() {
    let dir = TestDir::new();
    let store = store(&dir);
    let mut base = vec![0u8; 64 * 1024];
    let mut state = 0x1234_5678_9abc_def0u64;
    for byte in &mut base {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        *byte = (state >> 33) as u8;
    }
    let mut changed = base.clone();
    for byte in &mut changed[1000..1100] {
        *byte ^= 0x5a;
    }
    let first = store.write(&Object::Blob(Blob::new(base.clone()))).unwrap();
    let second = store
        .write(&Object::Blob(Blob::new(changed.clone())))
        .unwrap();

    let source = metro_vrw::pack::LooseSource::new(&store, vec![first, second]);
    let written = metro_vrw::pack::write_pack_from(
        &store.packs_dir(),
        &source,
        metro_vrw::pack::PackWriteOptions {
            delta: true,
            ..Default::default()
        },
    )
    .unwrap();
    let index =
        PackIndex::decode(&fs::read(&written.index_path).unwrap(), written.pack_bytes).unwrap();
    assert_eq!(index.version, INDEX_VERSION_V2);
    assert!(
        index.entries.iter().any(PackEntry::is_delta),
        "expected at least one delta entry"
    );

    let packs = PackSet::load(store.metro_dir(), LockMode::None).unwrap();
    for (id, expected) in [(first, &base), (second, &changed)] {
        let loose = packs.read(id).unwrap().expect("packed object");
        let payload = zstd::stream::decode_all(&loose[metro_format::HEADER_LEN..]).unwrap();
        assert_eq!(&payload, expected);
    }
}

#[test]
fn delta_hints_prefer_the_same_path_version() {
    let dir = TestDir::new();
    let store = store(&dir);
    let mut first = vec![0u8; 64 * 1024];
    let mut state = 0x0f1e_2d3c_4b5a_6978u64;
    for byte in &mut first {
        state = state
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1);
        *byte = (state >> 33) as u8;
    }
    let mut second = first.clone();
    for byte in &mut second[2000..2100] {
        *byte ^= 0x33;
    }
    // Same-sized unrelated blobs would otherwise compete for the base slot.
    let mut decoys = Vec::new();
    for seed in 0..4u8 {
        let mut decoy = vec![0u8; 64 * 1024];
        let mut state = 0x1111_2222_3333_4444u64 + u64::from(seed);
        for byte in &mut decoy {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            *byte = (state >> 33) as u8;
        }
        decoys.push(store.write(&Object::Blob(Blob::new(decoy))).unwrap());
    }
    let first_id = store
        .write(&Object::Blob(Blob::new(first.clone())))
        .unwrap();
    let second_id = store
        .write(&Object::Blob(Blob::new(second.clone())))
        .unwrap();

    let mut ids = decoys.clone();
    ids.push(first_id);
    ids.push(second_id);
    let source = metro_vrw::pack::LooseSource::new(&store, ids);
    let mut hints = metro_vrw::pack::DeltaHints::new();
    hints.insert(first_id, 42);
    hints.insert(second_id, 42);
    let written = metro_vrw::pack::write_pack_from_hinted(
        &store.packs_dir(),
        &source,
        metro_vrw::pack::PackWriteOptions {
            delta: true,
            ..Default::default()
        },
        Some(&hints),
    )
    .unwrap();

    let index =
        PackIndex::decode(&fs::read(&written.index_path).unwrap(), written.pack_bytes).unwrap();
    let entry = index
        .entries
        .iter()
        .find(|entry| entry.id == second_id)
        .expect("second version packed");
    assert!(
        entry.is_delta(),
        "same-path version should be stored as a delta"
    );
    assert_eq!(
        entry.base_id, first_id,
        "delta base must be the same-path version, not a size neighbour"
    );

    let packs = PackSet::load(store.metro_dir(), LockMode::None).unwrap();
    let loose = packs.read(second_id).unwrap().expect("packed object");
    let payload = zstd::stream::decode_all(&loose[metro_format::HEADER_LEN..]).unwrap();
    assert_eq!(payload, second);
}

#[test]
fn roundtrip_through_a_pack() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 8);
    let written = write(&store, &ids);
    assert_eq!(written.objects, 8);
    assert_eq!(written.id.len(), PACK_ID_HEX_LEN);
    assert!(written.pack_path.is_file());
    assert!(written.index_path.is_file());

    let set = PackSet::load(store.metro_dir(), LockMode::Shared).unwrap();
    assert_eq!(set.pack_count(), 1);
    assert_eq!(set.object_count(), 8);
    assert!(set.warnings().is_empty());
    for id in &ids {
        assert!(set.contains(*id));
        assert_eq!(set.object_type(*id), Some(ObjectType::Blob));
        let raw = set.read(*id).unwrap().unwrap();
        assert_eq!(raw, loose_bytes(&store, *id));
    }
    assert!(set.verify().is_empty());
}

#[test]
fn pack_id_is_deterministic_and_republishing_is_a_no_op() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 4);
    let first = write(&store, &ids);
    let second = write(&store, &ids);
    assert_eq!(first.id, second.id);
    assert_eq!(
        fs::read_dir(store.packs_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_file())
            .count(),
        2
    );
}

#[test]
fn detects_pack_checksum_corruption() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 2);
    let written = write(&store, &ids);
    let mut bytes = fs::read(&written.pack_path).unwrap();
    bytes[PACK_HEADER_LEN as usize] ^= 0xff;
    fs::write(&written.pack_path, bytes).unwrap();
    let pack = PackFile::open(&written.pack_path).unwrap();
    assert!(matches!(
        pack.verify_checksum(),
        Err(StorageError::PackCorrupt(_))
    ));
}

#[test]
fn detects_index_corruption() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 2);
    let written = write(&store, &ids);
    let mut bytes = fs::read(&written.index_path).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 0xff;
    let pack_len = fs::metadata(&written.pack_path).unwrap().len();
    assert!(matches!(
        PackIndex::decode(&bytes, pack_len),
        Err(StorageError::PackCorrupt(_))
    ));
}

#[test]
fn index_without_a_pack_is_an_orphan() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 2);
    let written = write(&store, &ids);
    fs::remove_file(&written.pack_path).unwrap();
    let set = PackSet::load(store.metro_dir(), LockMode::Shared).unwrap();
    assert!(set.is_empty());
    assert_eq!(set.orphan_indexes().len(), 1);
    assert!(!set.contains(ids[0]));
}

#[test]
fn pack_without_an_index_is_an_orphan() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 2);
    let written = write(&store, &ids);
    fs::remove_file(&written.index_path).unwrap();
    let set = PackSet::load(store.metro_dir(), LockMode::Shared).unwrap();
    assert!(set.is_empty());
    assert_eq!(set.orphan_packs().len(), 1);
}

#[test]
fn index_for_a_different_pack_is_rejected() {
    let dir = TestDir::new();
    let store = store(&dir);
    let first = blobs_named(&store, "alpha", 2);
    let second = blobs_named(&store, "beta", 2);
    let a = write(&store, &first);
    let b = write(&store, &second);
    // Point B's index at A's pack checksum: the pair must be rejected.
    let a_bytes = fs::read(&a.index_path).unwrap();
    let a_checksum = &a_bytes[INDEX_MAGIC.len() + 4..][..CHECKSUM_LEN];
    let mut bytes = fs::read(&b.index_path).unwrap();
    bytes[INDEX_MAGIC.len() + 4..][..CHECKSUM_LEN].copy_from_slice(a_checksum);
    let body_len = bytes.len() - CHECKSUM_LEN;
    let checksum = blake3::hash(&bytes[..body_len]);
    bytes[body_len..].copy_from_slice(checksum.as_bytes());
    fs::write(&b.index_path, bytes).unwrap();

    let set = PackSet::load(store.metro_dir(), LockMode::Shared).unwrap();
    assert_eq!(set.pack_count(), 1);
    assert_eq!(set.verify().len(), 1);
    assert!(set.warnings().is_empty());
    assert!(set.contains(first[0]));
    assert!(!set.contains(second[0]));
}

#[test]
fn rejects_unsorted_index_entries() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 3);
    let written = write(&store, &ids);
    let pack = PackFile::open(&written.pack_path).unwrap();
    let bytes = fs::read(&written.index_path).unwrap();
    let mut index = PackIndex::decode(&bytes, pack.len()).unwrap();
    index.entries.reverse();
    let encoded = index.encode();
    assert!(matches!(
        PackIndex::decode(&encoded, pack.len()),
        Err(StorageError::PackCorrupt(_))
    ));
}

#[test]
fn pack_lock_allows_many_readers_but_one_pruner() {
    let dir = TestDir::new();
    let store = store(&dir);
    let first = PackLock::acquire_shared(store.metro_dir()).unwrap();
    let second = PackLock::try_acquire_shared(store.metro_dir()).unwrap();
    assert!(matches!(
        PackLock::try_acquire_exclusive(store.metro_dir()),
        Err(StorageError::LockBusy)
    ));
    drop(first);
    drop(second);

    let exclusive = PackLock::try_acquire_exclusive(store.metro_dir()).unwrap();
    assert!(matches!(
        PackLock::try_acquire_shared(store.metro_dir()),
        Err(StorageError::LockBusy)
    ));
    drop(exclusive);
    PackLock::try_acquire_shared(store.metro_dir()).unwrap();
}

#[test]
fn parallel_build_is_deterministic_and_matches_sequential() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 64);
    let sequential = {
        let source = metro_vrw::pack::LooseSource::new(&store, ids.clone());
        metro_vrw::pack::write_pack_from(
            &store.packs_dir(),
            &source,
            metro_vrw::pack::PackWriteOptions {
                workers: 1,
                ..Default::default()
            },
        )
        .unwrap()
    };
    // A different size of the same content must produce the same pack id.
    let parallel = {
        let source = metro_vrw::pack::LooseSource::new(&store, ids.clone());
        metro_vrw::pack::write_pack_from(
            &store.packs_dir(),
            &source,
            metro_vrw::pack::PackWriteOptions {
                workers: 8,
                batch_objects: 7,
                ..Default::default()
            },
        )
        .unwrap()
    };
    assert_eq!(sequential.id, parallel.id);
    assert_eq!(sequential.pack_bytes, parallel.pack_bytes);
    assert_eq!(
        fs::read(&sequential.pack_path).unwrap(),
        fs::read(&parallel.pack_path).unwrap()
    );

    let set = PackSet::load(store.metro_dir(), LockMode::Shared).unwrap();
    for id in &ids {
        assert_eq!(set.read(*id).unwrap().unwrap(), loose_bytes(&store, *id));
    }
}

#[test]
fn builds_a_pack_from_another_pack() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 16);
    let original = write(&store, &ids);

    let source_set = PackSet::load(store.metro_dir(), LockMode::Shared).unwrap();
    let source = metro_vrw::pack::PackSetSource::new(&source_set);
    let rebuilt = metro_vrw::pack::write_pack_from(
        &store.packs_dir(),
        &source,
        metro_vrw::pack::PackWriteOptions {
            workers: 4,
            ..Default::default()
        },
    )
    .unwrap();

    // Same objects in the same order -> same deterministic pack id.
    assert_eq!(rebuilt.id, original.id);
    assert_eq!(rebuilt.objects, ids.len());
    assert!(rebuilt.pack_path.is_file());
}

#[test]
fn batch_bounds_are_respected() {
    let dir = TestDir::new();
    let store = store(&dir);
    let ids = blobs(&store, 100);
    let source = metro_vrw::pack::LooseSource::new(&store, ids.clone());
    let options = metro_vrw::pack::PackWriteOptions {
        workers: 4,
        batch_objects: 13,
        batch_bytes: u64::MAX,
        verify_entries: true,
        delta: false,
    };
    let mut start = 0;
    let mut batches = 0;
    while start < ids.len() {
        let end = metro_vrw::pack::batch_end(&ids, start, &source, options);
        assert!(end > start);
        assert!(end - start <= 13);
        start = end;
        batches += 1;
    }
    assert_eq!(batches, 100usize.div_ceil(13));
}

#[test]
fn rejects_an_empty_pack() {
    let dir = TestDir::new();
    let store = store(&dir);
    assert!(matches!(
        metro_vrw::pack::write_pack(&store.packs_dir(), &[], |_| Ok(Vec::new())),
        Err(StorageError::EmptyPack)
    ));
}
