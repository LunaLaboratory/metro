//! Loose object writing (V5).
//!
//! `metro-storage` decodes and verifies objects; this module owns the write
//! path: encode, compress, temp file, rename and directory fsync. `Tx` passes
//! its pending-directory set here so `write_object_deferred` can batch dir
//! fsyncs.

use std::collections::BTreeSet;
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use metro_domain::{Object, ObjectId};
use metro_format::{encode_object, object_id, HEADER_LEN};
use metro_storage::{profile, ObjectStore, StorageError};

const COMPRESSION_LEVEL: i32 = 3;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Write one object immediately (file + directory fsync).
pub fn write_object(store: &ObjectStore, object: &Object) -> Result<ObjectId, StorageError> {
    write_object_internal(store, object, None)
}

/// Write one object and collect the directories whose entries changed.
///
/// File data is fsynced per object; only directory fsyncs are deferred. The
/// caller must call `flush_pending` before making the object reachable from a
/// ref.
pub fn write_object_deferred(
    store: &ObjectStore,
    object: &Object,
    pending: &mut BTreeSet<PathBuf>,
) -> Result<ObjectId, StorageError> {
    write_object_internal(store, object, Some(pending))
}

fn write_object_internal(
    store: &ObjectStore,
    object: &Object,
    deferred: Option<&mut BTreeSet<PathBuf>>,
) -> Result<ObjectId, StorageError> {
    let encode_start = profile::stamp();
    let raw = encode_object(object)?;
    profile::since(profile::ENCODE, encode_start);
    let id = object_id(&raw);
    let payload = &raw[HEADER_LEN..];
    if payload.len() > store.max_object_size() as usize {
        return Err(StorageError::PayloadTooLarge {
            len: payload.len(),
            max: store.max_object_size() as usize,
        });
    }

    let final_path = store.object_path(id);
    if final_path.is_file() {
        store.verify(id)?;
        return Ok(id);
    }

    let metro_dir = store.metro_dir();
    let objects_dir = metro_dir.join("objects");
    let objects_existed = objects_dir.is_dir();
    crate::write::init_layout(metro_dir)?;
    let parent = final_path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "object path has no parent"))?;
    let fanout_existed = parent.is_dir();
    fs::create_dir_all(parent)?;

    let compress_start = profile::stamp();
    let compressed = zstd::bulk::compress(payload, COMPRESSION_LEVEL)?;
    profile::since(profile::COMPRESS, compress_start);
    let temp_start = profile::stamp();
    let temp = write_temp(store, &raw[..HEADER_LEN], &compressed)?;
    profile::since(profile::TEMP_WRITE, temp_start);

    #[cfg(feature = "fault")]
    metro_storage::fault::hit(metro_storage::fault::FaultPoint::ObjectBeforeRename)?;

    let rename_start = profile::stamp();
    match crate::write::rename_with_retry(&temp, &final_path) {
        Ok(()) => {}
        Err(error) => {
            let _ = fs::remove_file(&temp);
            if final_path.is_file() {
                store.verify(id)?;
                return Ok(id);
            }
            return Err(error.into());
        }
    }
    profile::since(profile::RENAME, rename_start);
    #[cfg(feature = "fault")]
    metro_storage::fault::hit(metro_storage::fault::FaultPoint::ObjectAfterRename)?;

    if let Some(pending) = deferred {
        pending.insert(parent.to_path_buf());
        pending.insert(objects_dir.clone());
        if let Some(metro_dir) = objects_dir.parent() {
            pending.insert(metro_dir.to_path_buf());
        }
    } else if !store.durability().is_unsafe() {
        let dir_start = profile::stamp();
        crate::write::fsync_dir(parent)?;
        profile::since(profile::DIR_SYNC, dir_start);
        // A newly created fanout directory is a new entry in `objects/`.
        // Without syncing the parent, a power loss can drop the directory
        // (and the object inside it) while the later, synced ref survives.
        if !fanout_existed {
            crate::write::fsync_dir(&objects_dir)?;
            if !objects_existed {
                crate::write::fsync_dir(metro_dir)?;
            }
        }
    }
    Ok(id)
}

/// Fsync every directory touched by `write_object_deferred` calls.
pub fn flush_pending(
    store: &ObjectStore,
    pending: &mut BTreeSet<PathBuf>,
) -> Result<(), StorageError> {
    if pending.is_empty() {
        return Ok(());
    }
    let dirs: Vec<PathBuf> = std::mem::take(pending).into_iter().collect();
    if store.durability().is_unsafe() {
        return Ok(());
    }
    for dir in dirs {
        crate::write::fsync_dir(&dir)?;
    }
    Ok(())
}

fn write_temp(
    store: &ObjectStore,
    header: &[u8],
    compressed: &[u8],
) -> Result<PathBuf, StorageError> {
    let dir = store.metro_dir().join("objects").join("tmp");
    fs::create_dir_all(&dir)?;
    for _ in 0..100 {
        let path = dir.join(format!(
            "{}-{}.tmp",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        file.write_all(header)?;
        file.write_all(compressed)?;
        if !store.durability().is_unsafe() {
            let sync_start = profile::stamp();
            file.sync_all()?;
            profile::counters::inc(profile::counters::FILE_FSYNC);
            profile::since(profile::FILE_SYNC, sync_start);
        }
        return Ok(path);
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temp file",
    )
    .into())
}
