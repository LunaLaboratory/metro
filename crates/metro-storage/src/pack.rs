//! Packfile storage (v1). See `docs/PACK.md`.
//!
//! A pack is a concatenation of raw *loose object files* (`magic || type ||
//! version || payload_len || zstd(payload)`) with a header and a trailing
//! checksum. Object boundaries exist only in the index, which is published
//! after the pack.
//!
//! ```text
//! pack:  "METROPACK" || u32 version || u32 count || entries... || [u8;32]
//! index: "METROPIDX" || u32 version || [u8;32] pack_checksum
//!        || u32 count || entries... || [u8;32]
//! entry: [u8;32] id || u64 offset || u32 stored_len || u8 type || u8 version
//!        || u32 payload_len
//! ```

use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use metro_domain::{ObjectId, ObjectType};
use metro_format::{decode_header, HEADER_LEN};

use crate::profile;
use crate::ObjectStore;
use crate::StorageError;

use fs4::fs_std::FileExt;

pub const PACK_MAGIC: &[u8; 9] = b"METROPACK";
pub const INDEX_MAGIC: &[u8; 9] = b"METROPIDX";
pub const PACK_VERSION: u32 = 1;
pub const INDEX_VERSION: u32 = 1;
pub const MAX_PACK_OBJECTS: u32 = 10_000_000;
/// `[u8;32] id || u64 offset || u32 stored_len || u8 type || u8 version || u32 payload_len`
pub const INDEX_ENTRY_LEN: usize = 50;
pub const CHECKSUM_LEN: usize = 32;
pub const PACK_ID_HEX_LEN: usize = 32;

const PACK_HEADER_LEN: u64 = (PACK_MAGIC.len() + 4 + 4) as u64;
const INDEX_HEADER_LEN: usize = INDEX_MAGIC.len() + 4 + CHECKSUM_LEN + 4;

static PACK_TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// One object inside a pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackEntry {
    pub id: ObjectId,
    pub offset: u64,
    pub stored_len: u32,
    pub object_type: ObjectType,
    pub object_version: u8,
    pub payload_len: u32,
}

/// The index of a single pack (`pack-<id>.idx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackIndex {
    pub pack_checksum: [u8; CHECKSUM_LEN],
    pub entries: Vec<PackEntry>,
}

impl PackIndex {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(
            INDEX_HEADER_LEN + self.entries.len() * INDEX_ENTRY_LEN + CHECKSUM_LEN,
        );
        out.extend_from_slice(INDEX_MAGIC);
        out.extend_from_slice(&INDEX_VERSION.to_le_bytes());
        out.extend_from_slice(&self.pack_checksum);
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for entry in &self.entries {
            out.extend_from_slice(entry.id.as_bytes());
            out.extend_from_slice(&entry.offset.to_le_bytes());
            out.extend_from_slice(&entry.stored_len.to_le_bytes());
            out.push(entry.object_type.as_u8());
            out.push(entry.object_version);
            out.extend_from_slice(&entry.payload_len.to_le_bytes());
        }
        let checksum = blake3::hash(&out);
        out.extend_from_slice(checksum.as_bytes());
        out
    }

    /// Decode and structurally validate an index against a pack of `pack_len`
    /// bytes. The index checksum, entry ordering and offsets are verified.
    pub fn decode(bytes: &[u8], pack_len: u64) -> Result<PackIndex, StorageError> {
        if bytes.len() < INDEX_HEADER_LEN + CHECKSUM_LEN {
            return Err(corrupt("index is too short"));
        }
        if &bytes[..INDEX_MAGIC.len()] != INDEX_MAGIC {
            return Err(corrupt("bad index magic"));
        }
        let version = u32::from_le_bytes(read_u32(bytes, INDEX_MAGIC.len())?);
        if version != INDEX_VERSION {
            return Err(corrupt(format!("unsupported index version {version}")));
        }
        let mut pack_checksum = [0u8; CHECKSUM_LEN];
        let checksum_at = INDEX_MAGIC.len() + 4;
        pack_checksum.copy_from_slice(&bytes[checksum_at..checksum_at + CHECKSUM_LEN]);
        let declared = u32::from_le_bytes(read_u32(bytes, checksum_at + CHECKSUM_LEN)?);
        let body_len = bytes.len() - CHECKSUM_LEN;
        let expected_body = INDEX_HEADER_LEN + declared as usize * INDEX_ENTRY_LEN;
        if expected_body != body_len {
            return Err(corrupt(format!(
                "index length mismatch: header says {declared} entries"
            )));
        }
        if declared > MAX_PACK_OBJECTS {
            return Err(corrupt(format!("index declares {declared} objects")));
        }
        let actual = blake3::hash(&bytes[..body_len]);
        if actual.as_bytes() != &bytes[body_len..] {
            return Err(corrupt("index checksum mismatch"));
        }
        let data_end = pack_len.saturating_sub(CHECKSUM_LEN as u64);
        let mut entries = Vec::with_capacity(declared as usize);
        let mut previous: Option<ObjectId> = None;
        for index in 0..declared as usize {
            let at = INDEX_HEADER_LEN + index * INDEX_ENTRY_LEN;
            let mut id_bytes = [0u8; 32];
            id_bytes.copy_from_slice(&bytes[at..at + 32]);
            let id = ObjectId::from_bytes(id_bytes);
            if let Some(previous) = previous {
                if previous >= id {
                    return Err(corrupt("index entries are not sorted"));
                }
            }
            previous = Some(id);
            let offset = u64::from_le_bytes(
                bytes[at + 32..at + 40]
                    .try_into()
                    .map_err(|_| corrupt("index entry is short"))?,
            );
            let stored_len = u32::from_le_bytes(read_u32(bytes, at + 40)?);
            let object_type = ObjectType::from_u8(bytes[at + 44])
                .map_err(|_| corrupt("index entry has an invalid object type"))?;
            let object_version = bytes[at + 45];
            let payload_len = u32::from_le_bytes(read_u32(bytes, at + 46)?);
            let stored_len_u64 = u64::from(stored_len);
            if stored_len_u64 < HEADER_LEN as u64 {
                return Err(corrupt("index entry is shorter than an object header"));
            }
            if offset < PACK_HEADER_LEN || offset > data_end || stored_len_u64 > data_end - offset {
                return Err(corrupt("index entry lies outside the pack"));
            }
            entries.push(PackEntry {
                id,
                offset,
                stored_len,
                object_type,
                object_version,
                payload_len,
            });
        }
        Ok(PackIndex {
            pack_checksum,
            entries,
        })
    }

    pub fn find(&self, id: ObjectId) -> Option<&PackEntry> {
        self.entries
            .binary_search_by(|entry| entry.id.cmp(&id))
            .ok()
            .map(|index| &self.entries[index])
    }
}

/// A published pack file, opened once for repeated positional reads.
#[derive(Debug)]
pub struct PackFile {
    path: PathBuf,
    file: File,
    len: u64,
    checksum: [u8; CHECKSUM_LEN],
    object_count: u32,
}

impl PackFile {
    pub fn open(path: &Path) -> Result<PackFile, StorageError> {
        let file = File::open(path)?;
        let len = file.metadata()?.len();
        if len < PACK_HEADER_LEN + CHECKSUM_LEN as u64 {
            return Err(corrupt("pack is too short"));
        }
        let mut header = [0u8; 17];
        read_exact_at(&file, &mut header, 0)?;
        if &header[..PACK_MAGIC.len()] != PACK_MAGIC {
            return Err(corrupt("bad pack magic"));
        }
        let version = u32::from_le_bytes(read_u32(&header, PACK_MAGIC.len())?);
        if version != PACK_VERSION {
            return Err(corrupt(format!("unsupported pack version {version}")));
        }
        let object_count = u32::from_le_bytes(read_u32(&header, PACK_MAGIC.len() + 4)?);
        if object_count > MAX_PACK_OBJECTS {
            return Err(corrupt(format!("pack declares {object_count} objects")));
        }
        let mut checksum = [0u8; CHECKSUM_LEN];
        read_exact_at(&file, &mut checksum, len - CHECKSUM_LEN as u64)?;
        Ok(PackFile {
            path: path.to_path_buf(),
            file,
            len,
            checksum,
            object_count,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn len(&self) -> u64 {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn checksum(&self) -> [u8; CHECKSUM_LEN] {
        self.checksum
    }

    pub fn object_count(&self) -> u32 {
        self.object_count
    }

    /// Read the raw loose-object bytes for `entry` and check that the stored
    /// header matches the index metadata.
    pub fn read_entry(&self, entry: &PackEntry) -> Result<Vec<u8>, StorageError> {
        let data_end = self.len - CHECKSUM_LEN as u64;
        if entry.offset < PACK_HEADER_LEN
            || entry.offset > data_end
            || u64::from(entry.stored_len) > data_end - entry.offset
        {
            return Err(corrupt("index entry lies outside the pack"));
        }
        let mut bytes = vec![0u8; entry.stored_len as usize];
        read_exact_at(&self.file, &mut bytes, entry.offset)?;
        let header = decode_header(&bytes, u32::MAX)?;
        if header.object_type != entry.object_type
            || header.version != entry.object_version
            || header.payload_len != entry.payload_len
        {
            return Err(corrupt(format!(
                "pack entry {} does not match its index",
                entry.id
            )));
        }
        Ok(bytes)
    }

    /// Fsync the pack file.
    pub fn sync_all(&self) -> Result<(), StorageError> {
        sync_file(&self.path)
    }

    /// Stream the whole pack and compare the trailing checksum.
    pub fn verify_checksum(&self) -> Result<(), StorageError> {
        let mut hasher = blake3::Hasher::new();
        let mut file = File::open(&self.path)?;
        let mut buffer = vec![0u8; 1024 * 1024];
        let mut remaining = self.len - CHECKSUM_LEN as u64;
        while remaining > 0 {
            let want = remaining.min(buffer.len() as u64) as usize;
            file.read_exact(&mut buffer[..want])?;
            hasher.update(&buffer[..want]);
            remaining -= want as u64;
        }
        if hasher.finalize().as_bytes() != &self.checksum {
            return Err(corrupt("pack checksum mismatch"));
        }
        Ok(())
    }

    /// Verify the index belongs to this pack, then every entry byte range.
    pub fn verify_index(&self, index: &PackIndex) -> Result<(), StorageError> {
        if index.pack_checksum != self.checksum {
            return Err(corrupt("index does not belong to this pack"));
        }
        if index.entries.len() as u32 != self.object_count {
            return Err(corrupt("index entry count does not match the pack"));
        }
        self.verify_checksum()?;
        for entry in &index.entries {
            self.read_entry(entry)?;
        }
        Ok(())
    }
}

/// How `PackSet::load` should lock the pack set against maintenance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LockMode {
    /// Readers hold a shared lock for as long as the loaded set is alive.
    Shared,
    /// The caller already holds the exclusive maintenance lock.
    None,
}

/// Shared / exclusive lock over `.metro/packs`.
///
/// Readers hold the shared variant while a `PackSet` (and its open pack file
/// descriptors) is alive. `gc --prune-packed` takes the exclusive variant, so
/// it cannot delete loose objects while another process is still reading packs.
/// The lock file is persistent and never unlinked.
#[derive(Debug)]
pub struct PackLock {
    file: File,
}

impl PackLock {
    pub fn acquire_shared(metro_dir: &Path) -> Result<PackLock, StorageError> {
        let file = open_lock_file(metro_dir)?;
        file.lock_shared()?;
        Ok(PackLock { file })
    }

    /// Try to take the shared lock once, without blocking.
    pub fn try_acquire_shared(metro_dir: &Path) -> Result<PackLock, StorageError> {
        let file = open_lock_file(metro_dir)?;
        match file.try_lock_shared() {
            Ok(()) => Ok(PackLock { file }),
            Err(error) if crate::is_lock_busy(&error) => Err(StorageError::LockBusy),
            Err(error) => Err(error.into()),
        }
    }

    /// Try once. Returns `LockBusy` when another process holds any lock.
    pub fn try_acquire_exclusive(metro_dir: &Path) -> Result<PackLock, StorageError> {
        let file = open_lock_file(metro_dir)?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(PackLock { file }),
            Err(error) if crate::is_lock_busy(&error) => Err(StorageError::LockBusy),
            Err(error) => Err(error.into()),
        }
    }

    /// Retry until `timeout` elapses.
    pub fn acquire_exclusive(
        metro_dir: &Path,
        timeout: std::time::Duration,
    ) -> Result<PackLock, StorageError> {
        let start = std::time::Instant::now();
        loop {
            match Self::try_acquire_exclusive(metro_dir) {
                Ok(lock) => return Ok(lock),
                Err(StorageError::LockBusy) => {
                    if start.elapsed() >= timeout {
                        return Err(StorageError::LockBusy);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(25));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

impl Drop for PackLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

fn open_lock_file(metro_dir: &Path) -> Result<File, StorageError> {
    let path = metro_dir.join("locks").join("packs.lock");
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    Ok(OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)?)
}

/// A set of loaded packs, indexed by object id.
#[derive(Debug)]
pub struct PackSet {
    packs: Vec<LoadedPack>,
    by_id: BTreeMap<ObjectId, (usize, usize)>,
    warnings: Vec<String>,
    orphan_packs: Vec<PathBuf>,
    orphan_indexes: Vec<PathBuf>,
    packs_dir: PathBuf,
    _lock: Option<PackLock>,
}

#[derive(Debug)]
struct LoadedPack {
    id: String,
    index: PackIndex,
    file: PackFile,
    index_path: PathBuf,
}

impl PackSet {
    pub fn empty() -> Self {
        Self {
            packs: Vec::new(),
            by_id: BTreeMap::new(),
            warnings: Vec::new(),
            orphan_packs: Vec::new(),
            orphan_indexes: Vec::new(),
            packs_dir: PathBuf::new(),
            _lock: None,
        }
    }

    /// Load every `pack-<id>.idx` that has a matching `pack-<id>.pack`.
    ///
    /// Corrupt or mismatched pairs are skipped and reported as warnings, so a
    /// single bad pack never makes the repository unreadable. `fsck` surfaces
    /// the same problems as errors.
    ///
    /// With `LockMode::Shared` the returned set owns a shared lock on
    /// `locks/packs.lock`; it must stay alive until the pack fds are no longer
    /// used, which is what stops `gc --prune-packed` from deleting objects a
    /// reader is about to fetch.
    pub fn load(metro_dir: &Path, lock: LockMode) -> Result<PackSet, StorageError> {
        let mut set = Self::empty();
        set._lock = match lock {
            LockMode::Shared => Some(PackLock::acquire_shared(metro_dir)?),
            LockMode::None => None,
        };
        let packs_dir = metro_dir.join("packs");
        set.packs_dir = packs_dir.clone();
        if !packs_dir.is_dir() {
            return Ok(set);
        }
        let mut indexes: Vec<(String, PathBuf)> = Vec::new();
        let mut packs: BTreeMap<String, PathBuf> = BTreeMap::new();
        for entry in fs::read_dir(&packs_dir)? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(id) = parse_pack_name(&name, "pack") {
                packs.insert(id.to_owned(), entry.path());
            } else if let Some(id) = parse_pack_name(&name, "idx") {
                indexes.push((id.to_owned(), entry.path()));
            }
        }
        indexes.sort_by(|left, right| left.0.cmp(&right.0));
        let mut matched = std::collections::BTreeSet::new();
        for (id, index_path) in indexes {
            let Some(pack_path) = packs.get(&id) else {
                set.orphan_indexes.push(index_path);
                continue;
            };
            matched.insert(id.clone());
            match load_pair(&id, pack_path, &index_path) {
                Ok(loaded) => set.push(loaded),
                Err(error) => set.warnings.push(format!("pack-{id}: {error}")),
            }
        }
        for (id, path) in packs {
            if !matched.contains(&id) {
                set.orphan_packs.push(path);
            }
        }
        Ok(set)
    }

    fn push(&mut self, loaded: LoadedPack) {
        let slot = self.packs.len();
        for (entry_index, entry) in loaded.index.entries.iter().enumerate() {
            self.by_id.entry(entry.id).or_insert((slot, entry_index));
        }
        self.packs.push(loaded);
    }

    pub fn is_empty(&self) -> bool {
        self.packs.is_empty()
    }

    pub fn pack_count(&self) -> usize {
        self.packs.len()
    }

    pub fn object_count(&self) -> usize {
        self.by_id.len()
    }

    /// Harmless anomalies: orphan packs / indexes (safe to ignore, removable by
    /// a later cleanup). Corrupt pairs are *not* warnings — see `verify`.
    pub fn warnings(&self) -> Vec<String> {
        let mut out = Vec::new();
        for path in &self.orphan_packs {
            out.push(format!("pack without an index: {}", path.display()));
        }
        for path in &self.orphan_indexes {
            out.push(format!("index without a pack: {}", path.display()));
        }
        out
    }

    pub fn orphan_packs(&self) -> &[PathBuf] {
        &self.orphan_packs
    }

    pub fn orphan_indexes(&self) -> &[PathBuf] {
        &self.orphan_indexes
    }

    pub fn contains(&self, id: ObjectId) -> bool {
        self.by_id.contains_key(&id)
    }

    pub fn object_type(&self, id: ObjectId) -> Option<ObjectType> {
        self.by_id
            .get(&id)
            .map(|&(slot, entry)| self.packs[slot].index.entries[entry].object_type)
    }

    /// Stored (compressed) length from the index, without touching the pack.
    pub fn stored_len(&self, id: ObjectId) -> Option<u32> {
        self.by_id
            .get(&id)
            .map(|&(slot, entry)| self.packs[slot].index.entries[entry].stored_len)
    }

    /// `(pack_path, index_path)` for every loaded pack.
    pub fn pack_files(&self) -> Vec<(PathBuf, PathBuf)> {
        self.packs
            .iter()
            .map(|pack| (pack.file.path().to_path_buf(), pack.index_path.clone()))
            .collect()
    }

    /// Every index entry across all packs (duplicates included).
    pub fn entries(&self) -> Vec<PackEntry> {
        self.packs
            .iter()
            .flat_map(|pack| pack.index.entries.iter().copied())
            .collect()
    }

    pub fn total_bytes(&self) -> u64 {
        self.packs.iter().map(|pack| pack.file.len()).sum()
    }

    /// Read the raw loose-object bytes for `id` from a pack.
    pub fn read(&self, id: ObjectId) -> Result<Option<Vec<u8>>, StorageError> {
        let Some(&(slot, entry)) = self.by_id.get(&id) else {
            return Ok(None);
        };
        let pack = &self.packs[slot];
        let start = profile::stamp();
        let bytes = pack.file.read_entry(&pack.index.entries[entry])?;
        profile::since(profile::READ_IO, start);
        Ok(Some(bytes))
    }

    pub fn ids(&self) -> impl Iterator<Item = ObjectId> + '_ {
        self.by_id.keys().copied()
    }

    /// Full validation for `fsck`: packs that failed to load plus every loaded
    /// pack's whole-pack checksum. Entry headers are validated by `read_entry`
    /// whenever an object is read (fsck reads them all), so re-reading every
    /// entry here would only duplicate I/O.
    pub fn verify(&self) -> Vec<String> {
        let mut problems = self.warnings.clone();
        for pack in &self.packs {
            if pack.index.pack_checksum != pack.file.checksum() {
                problems.push(format!(
                    "pack-{}: index does not belong to this pack",
                    pack.id
                ));
                continue;
            }
            if pack.index.entries.len() as u32 != pack.file.object_count() {
                problems.push(format!(
                    "pack-{}: index entry count does not match the pack",
                    pack.id
                ));
                continue;
            }
            if let Err(error) = pack.file.verify_checksum() {
                problems.push(format!("pack-{}: {error}", pack.id));
            }
        }
        problems
    }

    /// Fsync every loaded pack and index, then the packs directory.
    ///
    /// `gc --prune-packed` calls this before deleting loose copies: those
    /// copies are the only remaining duplicate, so the pack must be durable
    /// (not merely readable) before they go away.
    pub fn sync(&self) -> Result<(), StorageError> {
        for pack in &self.packs {
            sync_file(pack.file.path())?;
            sync_file(&pack.index_path)?;
        }
        if !self.packs.is_empty() {
            crate::fsync_dir(&self.packs_dir)?;
        }
        Ok(())
    }
}

fn load_pair(id: &str, pack_path: &Path, index_path: &Path) -> Result<LoadedPack, StorageError> {
    let file = PackFile::open(pack_path)?;
    let bytes = fs::read(index_path)?;
    let index = PackIndex::decode(&bytes, file.len())?;
    if index.pack_checksum != file.checksum() {
        return Err(corrupt("index checksum does not match the pack"));
    }
    Ok(LoadedPack {
        id: id.to_owned(),
        index,
        file,
        index_path: index_path.to_path_buf(),
    })
}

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
}

impl Default for PackWriteOptions {
    fn default() -> Self {
        Self {
            workers: 1,
            batch_objects: 256,
            batch_bytes: 8 * 1024 * 1024,
            verify_entries: false,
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
    let built = build_pack_file(&temp, &ids, source, options);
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
        match crate::rename_with_retry(&temp, &pack_path) {
            Ok(()) => {}
            Err(error) => {
                let _ = fs::remove_file(&temp);
                return Err(error.into());
            }
        }
        crate::fsync_dir(packs_dir)?;
    }

    let index = PackIndex {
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
        if let Err(error) = crate::rename_with_retry(&index_temp, &index_path) {
            let _ = fs::remove_file(&index_temp);
            return Err(error.into());
        }
        crate::fsync_dir(packs_dir)?;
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

fn build_pack_file(
    path: &Path,
    ids: &[ObjectId],
    source: &(dyn PackSource + Sync),
    options: PackWriteOptions,
) -> Result<(Vec<PackEntry>, [u8; CHECKSUM_LEN], u64), StorageError> {
    let mut file = OpenOptions::new().write(true).create_new(true).open(path)?;
    let mut hasher = blake3::Hasher::new();
    put(&mut file, &mut hasher, PACK_MAGIC)?;
    put(&mut file, &mut hasher, &PACK_VERSION.to_le_bytes())?;
    put(&mut file, &mut hasher, &(ids.len() as u32).to_le_bytes())?;
    let mut offset = PACK_HEADER_LEN;
    let mut entries = Vec::with_capacity(ids.len());
    let mut start = 0;
    while start < ids.len() {
        let end = batch_end(ids, start, source, options);
        let batch = &ids[start..end];
        let loaded = read_batch(source, batch, options.workers)?;
        for (id, bytes) in batch.iter().zip(loaded) {
            validate_stored(*id, &bytes)?;
            let header = decode_header(&bytes, u32::MAX)?;
            put(&mut file, &mut hasher, &bytes)?;
            entries.push(PackEntry {
                id: *id,
                offset,
                stored_len: bytes.len() as u32,
                object_type: header.object_type,
                object_version: header.version,
                payload_len: header.payload_len,
            });
            offset += bytes.len() as u64;
        }
        start = end;
    }
    let checksum: [u8; CHECKSUM_LEN] = *hasher.finalize().as_bytes();
    file.write_all(&checksum)?;
    file.sync_all()?;
    Ok((entries, checksum, offset + CHECKSUM_LEN as u64))
}

/// End index of the next batch: bounded by object count and estimated bytes.
fn batch_end(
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

fn parse_pack_name<'a>(name: &'a str, extension: &str) -> Option<&'a str> {
    let stem = name.strip_suffix(&format!(".{extension}"))?;
    let id = stem.strip_prefix("pack-")?;
    if id.len() == PACK_ID_HEX_LEN && id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        Some(id)
    } else {
        None
    }
}

fn corrupt(message: impl Into<String>) -> StorageError {
    StorageError::PackCorrupt(message.into())
}

/// Fsync a file through a writable handle. `File::open` is read-only, and
/// `FlushFileBuffers` on Windows needs write access.
fn sync_file(path: &Path) -> Result<(), StorageError> {
    OpenOptions::new().write(true).open(path)?.sync_all()?;
    Ok(())
}

fn read_u32(bytes: &[u8], at: usize) -> Result<[u8; 4], StorageError> {
    bytes
        .get(at..at + 4)
        .ok_or_else(|| corrupt("truncated header"))?
        .try_into()
        .map_err(|_| corrupt("truncated header"))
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

#[cfg(unix)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    while !buf.is_empty() {
        match file.read_at(buf, offset) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(read) => {
                buf = &mut buf[read..];
                offset += read as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(read) => {
                buf = &mut buf[read..];
                offset += read as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ObjectStore;
    use metro_domain::{Blob, Object};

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

    fn write(store: &ObjectStore, ids: &[ObjectId]) -> WrittenPack {
        write_pack(&store.packs_dir(), ids, |id| {
            Ok(fs::read(store.object_path(id))?)
        })
        .unwrap()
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
            let source = LooseSource::new(&store, ids.clone());
            write_pack_from(
                &store.packs_dir(),
                &source,
                PackWriteOptions {
                    workers: 1,
                    ..Default::default()
                },
            )
            .unwrap()
        };
        // A different size of the same content must produce the same pack id.
        let parallel = {
            let source = LooseSource::new(&store, ids.clone());
            write_pack_from(
                &store.packs_dir(),
                &source,
                PackWriteOptions {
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
        let source = PackSetSource::new(&source_set);
        let rebuilt = write_pack_from(
            &store.packs_dir(),
            &source,
            PackWriteOptions {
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
        let source = LooseSource::new(&store, ids.clone());
        let options = PackWriteOptions {
            workers: 4,
            batch_objects: 13,
            batch_bytes: u64::MAX,
            verify_entries: true,
        };
        let mut start = 0;
        let mut batches = 0;
        while start < ids.len() {
            let end = batch_end(&ids, start, &source, options);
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
            write_pack(&store.packs_dir(), &[], |_| Ok(Vec::new())),
            Err(StorageError::EmptyPack)
        ));
    }
}
