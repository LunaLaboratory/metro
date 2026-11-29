//! Pack writing (V5).
//!
//! `metro-storage::pack` owns pack *reading*: discovery, index decoding,
//! checksum verification and lookups. This module owns publishing: build the
//! pack, fsync it, publish the index, and fsync the pack directory.
//!
//! A pack is a concatenation of raw *loose object files* (`magic || type ||
//! version || payload_len || zstd(payload)`) with a header and a trailing
//! checksum. Object boundaries exist only in the index, which is published
//! after the pack.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use metro_domain::{ObjectId, ObjectType};
use metro_format::{decode_header, HEADER_LEN};
use metro_storage::pack::{
    PackEntry, PackFile, PackIndex, PackSet, CHECKSUM_LEN, FLAG_DELTA, INDEX_VERSION_V1,
    INDEX_VERSION_V2, MAX_PACK_OBJECTS, PACK_MAGIC, PACK_VERSION_V1, PACK_VERSION_V2,
};
use metro_storage::{ObjectStore, StorageError};

use crate::write::{fsync_dir, rename_with_retry, sync_file};

/// `PACK_MAGIC || u32 version || u32 count`.
const PACK_HEADER_LEN: u64 = (PACK_MAGIC.len() + 4 + 4) as u64;

static PACK_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A pack that has been validated and published.
#[derive(Clone, Debug)]
pub struct WrittenPack {
    pub id: String,
    pub pack_path: PathBuf,
    pub index_path: PathBuf,
    pub objects: usize,
    pub pack_bytes: u64,
    pub index_bytes: u64,
}

/// Where pack bytes come from: loose objects, existing packs, or a mix.
pub trait PackSource {
    /// Candidate object ids. The builder sorts and dedups them.
    fn ids(&self) -> Vec<ObjectId>;
    /// Approximate on-disk size, used to bound batch memory.
    fn size_hint(&self, id: ObjectId) -> u64;
    /// Raw loose-object bytes (`magic || type || version || len || zstd`).
    fn load(&self, id: ObjectId) -> Result<Vec<u8>, StorageError>;
}

/// Tuning for the pack builder.
#[derive(Clone, Copy, Debug)]
pub struct PackWriteOptions {
    /// Parallel readers / verifiers. 1 keeps everything single-threaded.
    pub workers: usize,
    /// Maximum objects per batch (bounds the reorder buffer).
    pub batch_objects: usize,
    /// Maximum estimated bytes per batch.
    pub batch_bytes: u64,
    /// Re-read every entry after publishing. Off by default: entries are
    /// checked while writing; `fsck` re-reads them all anyway.
    pub verify_entries: bool,
    /// Write pack v2 and try zstd-dictionary deltas. Off by default, so the
    /// existing v1 format remains the default.
    pub delta: bool,
}

impl Default for PackWriteOptions {
    fn default() -> Self {
        Self {
            workers: 1,
            batch_objects: 256,
            batch_bytes: 8 * 1024 * 1024,
            verify_entries: false,
            delta: false,
        }
    }
}

impl PackWriteOptions {
    /// `min(2 × CPUs, 16)`, matching the default add worker count.
    pub fn default_workers() -> usize {
        std::thread::available_parallelism()
            .map(|parallelism| (parallelism.get() * 2).min(16))
            .unwrap_or(1)
            .max(1)
    }
}

/// A `PackSource` over loose objects in an `ObjectStore`.
pub struct LooseSource<'a> {
    store: &'a ObjectStore,
    ids: Vec<ObjectId>,
}

impl<'a> LooseSource<'a> {
    pub fn new(store: &'a ObjectStore, ids: Vec<ObjectId>) -> Self {
        Self { store, ids }
    }
}

impl PackSource for LooseSource<'_> {
    fn ids(&self) -> Vec<ObjectId> {
        self.ids.clone()
    }

    fn size_hint(&self, id: ObjectId) -> u64 {
        fs::metadata(self.store.object_path(id))
            .map(|metadata| metadata.len())
            .unwrap_or(0)
    }

    fn load(&self, id: ObjectId) -> Result<Vec<u8>, StorageError> {
        let bytes = fs::read(self.store.object_path(id))?;
        // Only verified content enters an immutable pack.
        self.store.verify_stored_only(id, &bytes)?;
        Ok(bytes)
    }
}

/// "Same path across versions" keys for delta base selection.
///
/// The key is opaque to this module: callers derive it from the path a blob
/// was committed at (for example `blake3(path)[..8]`). Two blobs with the same
/// key are versions of the same file, so the writer prefers them as a delta
/// pair before falling back to the recent-candidate heuristic.
///
/// Hints are advisory only. Missing or wrong keys change the compression
/// ratio, never the bytes that are stored.
#[derive(Clone, Debug, Default)]
pub struct DeltaHints {
    keys: std::collections::HashMap<ObjectId, u64>,
}

impl DeltaHints {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record the path key for `id`. The first key wins: hints are collected
    /// from newest to oldest, and the latest path a blob was seen at is the
    /// most useful one.
    pub fn insert(&mut self, id: ObjectId, key: u64) {
        self.keys.entry(id).or_insert(key);
    }

    pub fn key(&self, id: ObjectId) -> Option<u64> {
        self.keys.get(&id).copied()
    }

    pub fn len(&self) -> usize {
        self.keys.len()
    }

    pub fn is_empty(&self) -> bool {
        self.keys.is_empty()
    }
}

/// A `PackSource` over the objects already stored in a `PackSet`.
pub struct PackSetSource<'a> {
    packs: &'a PackSet,
    ids: Vec<ObjectId>,
}

impl<'a> PackSetSource<'a> {
    pub fn new(packs: &'a PackSet) -> Self {
        Self {
            packs,
            ids: packs.ids().collect(),
        }
    }

    /// Restrict the source to `ids` (used by reachability GC to drop
    /// unreachable objects while repacking).
    pub fn from_ids(packs: &'a PackSet, ids: Vec<ObjectId>) -> Self {
        Self { packs, ids }
    }
}

impl PackSource for PackSetSource<'_> {
    fn ids(&self) -> Vec<ObjectId> {
        self.ids.clone()
    }

    fn size_hint(&self, id: ObjectId) -> u64 {
        self.packs.stored_len(id).map(u64::from).unwrap_or(0)
    }

    fn load(&self, id: ObjectId) -> Result<Vec<u8>, StorageError> {
        self.packs.read(id)?.ok_or(StorageError::ObjectNotFound(id))
    }
}

/// Write `ids` into a new pack and publish it (single-threaded).
///
/// The pack is written to `packs/tmp`, fsynced, renamed to `packs/`, and only
/// then is the index published the same way. `load` returns the *loose object
/// file bytes* for an id. Publishing an identical pack twice is a no-op
/// because the pack id is derived from the content checksum.
pub fn write_pack(
    packs_dir: &Path,
    ids: &[ObjectId],
    load: impl Fn(ObjectId) -> Result<Vec<u8>, StorageError> + Sync,
) -> Result<WrittenPack, StorageError> {
    struct FnSource<'a, F> {
        ids: &'a [ObjectId],
        load: F,
    }

    impl<F> PackSource for FnSource<'_, F>
    where
        F: Fn(ObjectId) -> Result<Vec<u8>, StorageError> + Sync,
    {
        fn ids(&self) -> Vec<ObjectId> {
            self.ids.to_vec()
        }

        fn size_hint(&self, _id: ObjectId) -> u64 {
            0
        }

        fn load(&self, id: ObjectId) -> Result<Vec<u8>, StorageError> {
            (self.load)(id)
        }
    }

    let source = FnSource { ids, load };
    write_pack_from(packs_dir, &source, PackWriteOptions::default())
}

/// Build and publish a pack from any source.
///
/// Objects are read and validated in parallel batches, then appended to the
/// pack by a single writer so offsets stay sequential. See `docs/PACK.md` §6.
pub fn write_pack_from(
    packs_dir: &Path,
    source: &(dyn PackSource + Sync),
    options: PackWriteOptions,
) -> Result<WrittenPack, StorageError> {
    write_pack_from_hinted(packs_dir, source, options, None)
}

/// [`write_pack_from`] with advisory delta hints (see [`DeltaHints`]).
///
/// Without `options.delta` the hints are ignored and the pack is v1, identical
/// to `write_pack_from`.
pub fn write_pack_from_hinted(
    packs_dir: &Path,
    source: &(dyn PackSource + Sync),
    options: PackWriteOptions,
    hints: Option<&DeltaHints>,
) -> Result<WrittenPack, StorageError> {
    let mut ids = source.ids();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        return Err(StorageError::EmptyPack);
    }
    if ids.len() > MAX_PACK_OBJECTS as usize {
        return Err(corrupt("too many objects for one pack"));
    }
    let tmp_dir = packs_dir.join("tmp");
    fs::create_dir_all(&tmp_dir)?;
    let nonce = PACK_TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let temp = tmp_dir.join(format!("{}-{nonce}.pack.tmp", std::process::id()));
    let built = build_pack_file(&temp, &ids, source, options, hints);
    let (entries, checksum, pack_bytes) = match built {
        Ok(value) => value,
        Err(error) => {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
    };

    let pack_id = encode_hex(&checksum[..16]);
    let pack_path = packs_dir.join(format!("pack-{pack_id}.pack"));
    let index_path = packs_dir.join(format!("pack-{pack_id}.idx"));
    let already_published = pack_path.is_file();
    if already_published {
        let _ = fs::remove_file(&temp);
    } else {
        match rename_with_retry(&temp, &pack_path) {
            Ok(()) => {}
            Err(error) => {
                let _ = fs::remove_file(&temp);
                return Err(error.into());
            }
        }
        fsync_dir(packs_dir)?;
    }

    let index = PackIndex {
        version: if options.delta {
            INDEX_VERSION_V2
        } else {
            INDEX_VERSION_V1
        },
        pack_checksum: checksum,
        entries,
    };
    let index_bytes = index.encode();
    let index_len = index_bytes.len() as u64;
    if !index_path.is_file() {
        let index_temp = tmp_dir.join(format!("{}-{nonce}.idx.tmp", std::process::id()));
        let written = (|| -> Result<(), StorageError> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&index_temp)?;
            file.write_all(&index_bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = written {
            let _ = fs::remove_file(&index_temp);
            return Err(error);
        }
        if let Err(error) = rename_with_retry(&index_temp, &index_path) {
            let _ = fs::remove_file(&index_temp);
            return Err(error.into());
        }
        fsync_dir(packs_dir)?;
    }

    // Re-read what we just published so a broken pack can never be reported as
    // written (D14 publish step 10). The checksum covers every byte; entry
    // headers were validated while writing.
    let pack = PackFile::open(&pack_path)?;
    let stored = PackIndex::decode(&fs::read(&index_path)?, pack.len())?;
    if options.verify_entries {
        pack.verify_index(&stored)?;
    } else {
        pack.verify_checksum()?;
    }

    Ok(WrittenPack {
        id: pack_id,
        pack_path,
        index_path,
        objects: stored.entries.len(),
        pack_bytes,
        index_bytes: index_len,
    })
}

/// Fsync every loaded pack and index, then the packs directory.
///
/// `gc --prune-packed` calls this before deleting loose copies: those copies
/// are the only remaining duplicate, so the pack must be durable (not merely
/// readable) before they go away.
pub fn sync_packs(packs: &PackSet) -> Result<(), StorageError> {
    let files = packs.pack_files();
    for (pack, index) in &files {
        sync_file(pack)?;
        sync_file(index)?;
    }
    if let Some((pack, _)) = files.first() {
        if let Some(dir) = pack.parent() {
            fsync_dir(dir)?;
        }
    }
    Ok(())
}

fn build_pack_file(
    path: &Path,
    ids: &[ObjectId],
    source: &(dyn PackSource + Sync),
    options: PackWriteOptions,
    hints: Option<&DeltaHints>,
) -> Result<(Vec<PackEntry>, [u8; CHECKSUM_LEN], u64), StorageError> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut hasher = blake3::Hasher::new();
    let version = if options.delta {
        PACK_VERSION_V2
    } else {
        PACK_VERSION_V1
    };
    put(&mut file, &mut hasher, PACK_MAGIC)?;
    put(&mut file, &mut hasher, &version.to_le_bytes())?;
    put(&mut file, &mut hasher, &(ids.len() as u32).to_le_bytes())?;
    let mut offset = PACK_HEADER_LEN;
    let mut entries = Vec::with_capacity(ids.len());
    let mut candidates: Vec<DeltaCandidate> = Vec::new();
    let mut candidate_bytes = 0usize;
    let mut start = 0;
    while start < ids.len() {
        let end = batch_end(ids, start, source, options);
        let batch = &ids[start..end];
        let loaded = read_batch(source, batch, options.workers)?;
        for (id, bytes) in batch.iter().zip(loaded) {
            validate_stored(*id, &bytes)?;
            let header = decode_header(&bytes, u32::MAX)?;
            let mut flags = 0u8;
            let mut base_id = ObjectId::ZERO;
            let mut candidate_payload = None;
            let path_key = hints.and_then(|hints| hints.key(*id));
            let record = if options.delta {
                let mut payload = None;
                let mut delta = None;
                if header.object_type == ObjectType::Blob && header.payload_len >= MIN_DELTA_PAYLOAD
                {
                    let decoded = decode_payload(&bytes, header.payload_len)?;
                    if let Some((base, compressed)) = choose_delta(&candidates, &decoded, path_key)
                    {
                        let save_limit = bytes.len() - bytes.len() * DELTA_SAVING_PERCENT / 100;
                        if compressed.len() + DELTA_FIXED_LEN < save_limit {
                            base_id = base;
                            delta = Some(compressed);
                        }
                    }
                    payload = Some(decoded);
                }
                let mut record = Vec::new();
                if let Some(delta) = delta {
                    flags = FLAG_DELTA;
                    record.push(1);
                    record.extend_from_slice(base_id.as_bytes());
                    record.push(header.object_type.as_u8());
                    record.push(header.version);
                    record.extend_from_slice(&header.payload_len.to_le_bytes());
                    record.extend_from_slice(&(delta.len() as u32).to_le_bytes());
                    record.extend_from_slice(&delta);
                } else {
                    record.push(0);
                    record.extend_from_slice(&bytes);
                    // Only plain records may become a delta base: the format
                    // intentionally allows a chain depth of one.
                    candidate_payload = payload;
                }
                record
            } else {
                bytes
            };
            let stored_len = u32::try_from(record.len())
                .map_err(|_| corrupt(format!("object {id} is too large for a pack")))?;
            put(&mut file, &mut hasher, &record)?;
            entries.push(PackEntry {
                id: *id,
                offset,
                stored_len,
                object_type: header.object_type,
                object_version: header.version,
                payload_len: header.payload_len,
                flags,
                base_id,
            });
            offset += u64::from(stored_len);
            if let Some(payload) = candidate_payload {
                add_candidate(
                    *id,
                    payload,
                    path_key,
                    &mut candidates,
                    &mut candidate_bytes,
                );
            }
        }
        start = end;
    }
    let checksum: [u8; CHECKSUM_LEN] = *hasher.finalize().as_bytes();
    file.write_all(&checksum)?;
    file.sync_all()?;
    Ok((entries, checksum, offset + CHECKSUM_LEN as u64))
}

const MIN_DELTA_PAYLOAD: u32 = 4096;
const MAX_DICT_PAYLOAD: usize = 8 * 1024 * 1024;
const MAX_DICT_CANDIDATES: usize = 64;
const MAX_DICT_BYTES: usize = 64 * 1024 * 1024;
const DELTA_LEVEL: i32 = 3;
const DELTA_SAVING_PERCENT: usize = 5;
/// Same-path candidates tested before the size heuristic.
const MAX_PATH_CANDIDATES: usize = 4;
/// Recent candidates tested when no path hint matches.
const MAX_SIZE_CANDIDATES: usize = 4;
/// `kind + base_id + type + version + payload_len + delta_len`.
const DELTA_FIXED_LEN: usize = 43;

struct DeltaCandidate {
    id: ObjectId,
    payload: Vec<u8>,
    /// See [`DeltaHints`]: candidates with the same key are versions of the
    /// same path and are tried first.
    path_key: Option<u64>,
}

fn decode_payload(bytes: &[u8], payload_len: u32) -> Result<Vec<u8>, StorageError> {
    let payload = zstd::stream::decode_all(&bytes[HEADER_LEN..])
        .map_err(|_| corrupt("object payload is corrupt"))?;
    if payload.len() != payload_len as usize {
        return Err(corrupt("object payload length mismatch"));
    }
    Ok(payload)
}

/// Prefer a same-path candidate (previous version of this file), then fall
/// back to the most recent candidates of a similar size.
fn choose_delta(
    candidates: &[DeltaCandidate],
    payload: &[u8],
    path_key: Option<u64>,
) -> Option<(ObjectId, Vec<u8>)> {
    if let Some(key) = path_key {
        let mut best: Option<(ObjectId, Vec<u8>)> = None;
        let mut tested = 0;
        for candidate in candidates.iter().rev() {
            if candidate.path_key != Some(key) {
                continue;
            }
            if !size_compatible(candidate.payload.len(), payload.len()) {
                continue;
            }
            if let Some(compressed) = try_compress(&candidate.payload, payload) {
                if best
                    .as_ref()
                    .map(|(_, bytes)| compressed.len() < bytes.len())
                    .unwrap_or(true)
                {
                    best = Some((candidate.id, compressed));
                }
            }
            tested += 1;
            if tested >= MAX_PATH_CANDIDATES {
                break;
            }
        }
        if best.is_some() {
            return best;
        }
    }
    let mut best: Option<(ObjectId, Vec<u8>)> = None;
    let mut tested = 0;
    for candidate in candidates.iter().rev() {
        if !size_compatible(candidate.payload.len(), payload.len()) {
            continue;
        }
        if let Some(compressed) = try_compress(&candidate.payload, payload) {
            if best
                .as_ref()
                .map(|(_, bytes)| compressed.len() < bytes.len())
                .unwrap_or(true)
            {
                best = Some((candidate.id, compressed));
            }
        }
        tested += 1;
        if tested >= MAX_SIZE_CANDIDATES {
            break;
        }
    }
    best
}

fn size_compatible(base_len: usize, payload_len: usize) -> bool {
    if base_len == 0 {
        return false;
    }
    let ratio = base_len as f64 / payload_len.max(1) as f64;
    (0.5..=2.0).contains(&ratio)
}

fn try_compress(base: &[u8], payload: &[u8]) -> Option<Vec<u8>> {
    let mut compressor = zstd::bulk::Compressor::with_dictionary(DELTA_LEVEL, base).ok()?;
    compressor.compress(payload).ok()
}

fn add_candidate(
    id: ObjectId,
    payload: Vec<u8>,
    path_key: Option<u64>,
    candidates: &mut Vec<DeltaCandidate>,
    candidate_bytes: &mut usize,
) {
    if payload.len() > MAX_DICT_PAYLOAD {
        return;
    }
    while !candidates.is_empty()
        && (candidates.len() >= MAX_DICT_CANDIDATES
            || *candidate_bytes + payload.len() > MAX_DICT_BYTES)
    {
        *candidate_bytes -= candidates.remove(0).payload.len();
    }
    *candidate_bytes += payload.len();
    candidates.push(DeltaCandidate {
        id,
        payload,
        path_key,
    });
}

/// End index of the next batch: bounded by object count and estimated bytes.
///
/// Public so the batching test can drive it directly.
pub fn batch_end(
    ids: &[ObjectId],
    start: usize,
    source: &(dyn PackSource + Sync),
    options: PackWriteOptions,
) -> usize {
    let max_objects = options.batch_objects.max(1);
    let max_bytes = options.batch_bytes.max(1);
    let mut end = start;
    let mut bytes = 0u64;
    while end < ids.len() && end - start < max_objects {
        bytes = bytes.saturating_add(source.size_hint(ids[end]));
        end += 1;
        if bytes >= max_bytes {
            break;
        }
    }
    end.max(start + 1).min(ids.len())
}

/// Read and validate one batch, in parallel when configured.
fn read_batch(
    source: &(dyn PackSource + Sync),
    ids: &[ObjectId],
    workers: usize,
) -> Result<Vec<Vec<u8>>, StorageError> {
    let workers = workers.clamp(1, 64).min(ids.len().max(1));
    if workers <= 1 || ids.len() < 16 {
        let mut out = Vec::with_capacity(ids.len());
        for id in ids {
            out.push(source.load(*id)?);
        }
        return Ok(out);
    }
    let chunk = ids.len().div_ceil(workers);
    let mut collected: Vec<(usize, Vec<Vec<u8>>)> = Vec::new();
    let mut error: Option<StorageError> = None;
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for (index, slice) in ids.chunks(chunk).enumerate() {
            handles.push(
                scope.spawn(move || -> Result<(usize, Vec<Vec<u8>>), StorageError> {
                    let mut out = Vec::with_capacity(slice.len());
                    for id in slice {
                        out.push(source.load(*id)?);
                    }
                    Ok((index * chunk, out))
                }),
            );
        }
        for handle in handles {
            match handle.join() {
                Ok(Ok(value)) => collected.push(value),
                Ok(Err(found)) => {
                    if error.is_none() {
                        error = Some(found);
                    }
                }
                Err(_) => {
                    if error.is_none() {
                        error = Some(StorageError::Io(io::Error::other(
                            "pack worker thread panicked",
                        )));
                    }
                }
            }
        }
    });
    if let Some(error) = error {
        return Err(error);
    }
    collected.sort_by_key(|(start, _)| *start);
    let mut out = Vec::with_capacity(ids.len());
    for (_, chunk) in collected {
        out.extend(chunk);
    }
    Ok(out)
}

fn validate_stored(id: ObjectId, bytes: &[u8]) -> Result<(), StorageError> {
    if bytes.len() < HEADER_LEN || bytes.len() > u32::MAX as usize {
        return Err(corrupt(format!("object {id} has an invalid stored length")));
    }
    Ok(())
}

fn put(file: &mut File, hasher: &mut blake3::Hasher, bytes: &[u8]) -> io::Result<()> {
    hasher.update(bytes);
    file.write_all(bytes)
}

fn corrupt(message: impl Into<String>) -> StorageError {
    StorageError::PackCorrupt(message.into())
}

fn encode_hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}
