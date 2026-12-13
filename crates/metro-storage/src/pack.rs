//! Packfile storage (v1 / v2). See `docs/PACK.md`.
//!
//! v1 packs concatenate raw *loose object files* (`magic || type || version ||
//! payload_len || zstd(payload)`). v2 keeps the same outer checksum and adds a
//! one-byte record kind so a payload can be stored as a zstd dictionary delta
//! against another object in the same pack.
//!
//! ```text
//! pack v1: "METROPACK" || u32 1 || u32 count || records... || [u8;32]
//! pack v2: "METROPACK" || u32 2 || u32 count || records... || [u8;32]
//! record v2 plain: u8 0 || loose object file
//! record v2 delta: u8 1 || base_id[32] || type u8 || version u8
//!                   || payload_len u32 || delta_len u32 || delta
//! index v1 entry: id[32] offset u64 stored_len u32 type u8 version u8 payload_len u32
//! index v2 entry: v1 fields || flags u8 || base_id[32]
//! ```

use metro_domain::{ObjectId, ObjectType};
use metro_format::{decode_header, HEADER_LEN, MAGIC};
use std::collections::BTreeMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use crate::profile;
use crate::StorageError;

use fs4::fs_std::FileExt;

pub const PACK_MAGIC: &[u8; 9] = b"METROPACK";
pub const INDEX_MAGIC: &[u8; 9] = b"METROPIDX";
pub const PACK_VERSION_V1: u32 = 1;
pub const PACK_VERSION_V2: u32 = 2;
pub const PACK_VERSION: u32 = PACK_VERSION_V2;
pub const INDEX_VERSION_V1: u32 = 1;
pub const INDEX_VERSION_V2: u32 = 2;
pub const INDEX_VERSION: u32 = INDEX_VERSION_V2;
pub const FLAG_DELTA: u8 = 0b0000_0001;
pub const MAX_PACK_OBJECTS: u32 = 10_000_000;
/// Upper bound for a delta record's decompressed payload, matching the
/// default maximum object size. A corrupt index/record must not be able to
/// force a multi-gibibyte allocation before any validation happens.
pub const MAX_DELTA_PAYLOAD_LEN: u32 = 1024 * 1024 * 1024;
/// v1: `id[32] offset u64 stored_len u32 type u8 version u8 payload_len u32`.
pub const INDEX_ENTRY_LEN_V1: usize = 50;
/// v2 adds `flags u8 || base_id[32]`.
pub const INDEX_ENTRY_LEN: usize = 83;
pub const CHECKSUM_LEN: usize = 32;
pub const PACK_ID_HEX_LEN: usize = 32;
/// `kind + base_id + type + version + payload_len + delta_len`.
pub const DELTA_FIXED_LEN: usize = 1 + 32 + 1 + 1 + 4 + 4;

const PACK_HEADER_LEN: u64 = (PACK_MAGIC.len() + 4 + 4) as u64;
const INDEX_HEADER_LEN: usize = INDEX_MAGIC.len() + 4 + CHECKSUM_LEN + 4;

/// One object inside a pack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackEntry {
    pub id: ObjectId,
    pub offset: u64,
    pub stored_len: u32,
    pub object_type: ObjectType,
    pub object_version: u8,
    pub payload_len: u32,
    pub flags: u8,
    /// Base object for `FLAG_DELTA`; zero for plain records.
    pub base_id: ObjectId,
}

impl PackEntry {
    pub fn is_delta(&self) -> bool {
        self.flags & FLAG_DELTA != 0
    }
}

/// The index of a single pack (`pack-<id>.idx`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PackIndex {
    pub version: u32,
    pub pack_checksum: [u8; CHECKSUM_LEN],
    pub entries: Vec<PackEntry>,
}

impl PackIndex {
    pub fn encode(&self) -> Vec<u8> {
        let version = self.version.max(INDEX_VERSION_V1);
        let entry_len = if version == INDEX_VERSION_V1 {
            INDEX_ENTRY_LEN_V1
        } else {
            INDEX_ENTRY_LEN
        };
        let mut out =
            Vec::with_capacity(INDEX_HEADER_LEN + self.entries.len() * entry_len + CHECKSUM_LEN);
        out.extend_from_slice(INDEX_MAGIC);
        out.extend_from_slice(&version.to_le_bytes());
        out.extend_from_slice(&self.pack_checksum);
        out.extend_from_slice(&(self.entries.len() as u32).to_le_bytes());
        for entry in &self.entries {
            out.extend_from_slice(entry.id.as_bytes());
            out.extend_from_slice(&entry.offset.to_le_bytes());
            out.extend_from_slice(&entry.stored_len.to_le_bytes());
            out.push(entry.object_type.as_u8());
            out.push(entry.object_version);
            out.extend_from_slice(&entry.payload_len.to_le_bytes());
            if version == INDEX_VERSION_V2 {
                out.push(entry.flags);
                out.extend_from_slice(entry.base_id.as_bytes());
            }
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
        let entry_len = match version {
            INDEX_VERSION_V1 => INDEX_ENTRY_LEN_V1,
            INDEX_VERSION_V2 => INDEX_ENTRY_LEN,
            other => return Err(corrupt(format!("unsupported index version {other}"))),
        };
        let mut pack_checksum = [0u8; CHECKSUM_LEN];
        let checksum_at = INDEX_MAGIC.len() + 4;
        pack_checksum.copy_from_slice(&bytes[checksum_at..checksum_at + CHECKSUM_LEN]);
        let declared = u32::from_le_bytes(read_u32(bytes, checksum_at + CHECKSUM_LEN)?);
        let body_len = bytes.len() - CHECKSUM_LEN;
        let expected_body = INDEX_HEADER_LEN + declared as usize * entry_len;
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
            let at = INDEX_HEADER_LEN + index * entry_len;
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
            let (flags, base_id) = if version == INDEX_VERSION_V2 {
                let flags = bytes[at + 50];
                if flags & !FLAG_DELTA != 0 {
                    return Err(corrupt("index entry has unknown flags"));
                }
                let mut base = [0u8; 32];
                base.copy_from_slice(&bytes[at + 51..at + 83]);
                (flags, ObjectId::from_bytes(base))
            } else {
                (0, ObjectId::ZERO)
            };
            let stored_len_u64 = u64::from(stored_len);
            let minimum = if flags & FLAG_DELTA != 0 {
                DELTA_FIXED_LEN as u64
            } else if version == INDEX_VERSION_V2 {
                HEADER_LEN as u64 + 1
            } else {
                HEADER_LEN as u64
            };
            if stored_len_u64 < minimum {
                return Err(corrupt("index entry is shorter than its record"));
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
                flags,
                base_id,
            });
        }
        Ok(PackIndex {
            version,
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

/// A decoded object record from a pack.
#[derive(Clone, Debug)]
pub enum PackRecord {
    /// Complete loose object file bytes (`magic || type || version || len || zstd`).
    Plain(Vec<u8>),
    /// Delta record. `delta` is zstd-compressed payload using the base payload
    /// as a raw dictionary.
    Delta {
        base_id: ObjectId,
        object_type: ObjectType,
        object_version: u8,
        payload_len: u32,
        delta: Vec<u8>,
    },
}

/// A published pack file, opened once for repeated positional reads.
#[derive(Debug)]
pub struct PackFile {
    path: PathBuf,
    file: File,
    len: u64,
    version: u32,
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
        if version != PACK_VERSION_V1 && version != PACK_VERSION_V2 {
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
            version,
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

    pub fn version(&self) -> u32 {
        self.version
    }

    /// Read and structurally validate one record.
    pub fn read_entry(&self, entry: &PackEntry) -> Result<PackRecord, StorageError> {
        let data_end = self.len - CHECKSUM_LEN as u64;
        if entry.offset < PACK_HEADER_LEN
            || entry.offset > data_end
            || u64::from(entry.stored_len) > data_end - entry.offset
        {
            return Err(corrupt("index entry lies outside the pack"));
        }
        let mut bytes = vec![0u8; entry.stored_len as usize];
        read_exact_at(&self.file, &mut bytes, entry.offset)?;
        if self.version == PACK_VERSION_V1 {
            let header = decode_header(&bytes, u32::MAX)?;
            if header.object_type != entry.object_type
                || header.version != entry.object_version
                || header.payload_len != entry.payload_len
                || entry.is_delta()
            {
                return Err(corrupt(format!(
                    "pack entry {} does not match its index",
                    entry.id
                )));
            }
            return Ok(PackRecord::Plain(bytes));
        }
        let kind = *bytes
            .first()
            .ok_or_else(|| corrupt("pack record is empty"))?;
        let body = &bytes[1..];
        match kind {
            0 => {
                if entry.is_delta() {
                    return Err(corrupt(format!(
                        "pack entry {} is plain but index says delta",
                        entry.id
                    )));
                }
                let header = decode_header(body, u32::MAX)?;
                if header.object_type != entry.object_type
                    || header.version != entry.object_version
                    || header.payload_len != entry.payload_len
                {
                    return Err(corrupt(format!(
                        "pack entry {} does not match its index",
                        entry.id
                    )));
                }
                Ok(PackRecord::Plain(body.to_vec()))
            }
            1 => {
                if !entry.is_delta() || body.len() < DELTA_FIXED_LEN - 1 {
                    return Err(corrupt("delta record is truncated"));
                }
                let mut base = [0u8; 32];
                base.copy_from_slice(&body[..32]);
                let base_id = ObjectId::from_bytes(base);
                let object_type = ObjectType::from_u8(body[32])
                    .map_err(|_| corrupt("delta record has an invalid object type"))?;
                let object_version = body[33];
                let payload_len = u32::from_le_bytes(read_u32(body, 34)?);
                let delta_len = u32::from_le_bytes(read_u32(body, 38)?) as usize;
                if body.len() != DELTA_FIXED_LEN - 1 + delta_len {
                    return Err(corrupt("delta record length mismatch"));
                }
                if base_id != entry.base_id
                    || object_type != entry.object_type
                    || object_version != entry.object_version
                    || payload_len != entry.payload_len
                {
                    return Err(corrupt(format!(
                        "delta entry {} does not match its index",
                        entry.id
                    )));
                }
                Ok(PackRecord::Delta {
                    base_id,
                    object_type,
                    object_version,
                    payload_len,
                    delta: body[42..].to_vec(),
                })
            }
            other => Err(corrupt(format!("unknown pack record kind {other}"))),
        }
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
        if (self.version == PACK_VERSION_V1 && index.version != INDEX_VERSION_V1)
            || (self.version == PACK_VERSION_V2 && index.version != INDEX_VERSION_V2)
        {
            return Err(corrupt("pack and index versions do not match"));
        }
        self.verify_checksum()?;
        for entry in &index.entries {
            let record = self.read_entry(entry)?;
            if let PackRecord::Delta { base_id, .. } = record {
                let Some(base) = index.find(base_id) else {
                    return Err(corrupt(format!(
                        "delta entry {} has a missing base",
                        entry.id
                    )));
                };
                if base_id == entry.id || base.is_delta() {
                    return Err(corrupt(format!(
                        "delta entry {} has an invalid base",
                        entry.id
                    )));
                }
            }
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

    /// True when any loaded pack is v2 (deltas allowed), regardless of whether
    /// it currently holds a delta record. `gc --compact` uses this to preserve
    /// the writer's format instead of silently downgrading to v1.
    pub fn uses_delta(&self) -> bool {
        self.packs
            .iter()
            .any(|pack| pack.index.version == INDEX_VERSION_V2)
    }

    /// Read the raw loose-object bytes for `id` from a pack, resolving one
    /// delta level when necessary.
    pub fn read(&self, id: ObjectId) -> Result<Option<Vec<u8>>, StorageError> {
        self.read_inner(id, 0)
    }

    fn read_inner(&self, id: ObjectId, depth: u8) -> Result<Option<Vec<u8>>, StorageError> {
        if depth > 1 {
            return Err(corrupt("delta chain is too deep"));
        }
        let Some(&(slot, entry_index)) = self.by_id.get(&id) else {
            return Ok(None);
        };
        let pack = &self.packs[slot];
        let entry = &pack.index.entries[entry_index];
        let start = profile::stamp();
        let record = pack.file.read_entry(entry)?;
        profile::since(profile::READ_IO, start);
        match record {
            PackRecord::Plain(bytes) => Ok(Some(bytes)),
            PackRecord::Delta {
                base_id,
                object_type,
                object_version,
                payload_len,
                delta,
            } => {
                // `payload_len` comes from the (untrusted) record/index and
                // sizes the decompression below; reject oversized values
                // before allocating or decompressing anything.
                check_delta_payload_len(payload_len)?;
                let base_bytes = self
                    .read_inner(base_id, depth + 1)?
                    .ok_or_else(|| corrupt(format!("delta base {base_id} is missing")))?;
                let base_payload = zstd::stream::decode_all(&base_bytes[HEADER_LEN..])
                    .map_err(|_| corrupt("delta base payload is corrupt"))?;
                let mut decoder = zstd::bulk::Decompressor::with_dictionary(&base_payload)
                    .map_err(|_| corrupt("delta decoder could not load the base"))?;
                let payload = decoder
                    .decompress(&delta, payload_len as usize)
                    .map_err(|_| corrupt("delta payload is corrupt"))?;
                if payload.len() != payload_len as usize {
                    return Err(corrupt("delta payload length mismatch"));
                }
                let compressed = zstd::bulk::compress(&payload, 3)
                    .map_err(|_| corrupt("delta payload could not be recompressed"))?;
                let mut loose = Vec::with_capacity(HEADER_LEN + compressed.len());
                loose.extend_from_slice(MAGIC);
                loose.push(object_type.as_u8());
                loose.push(object_version);
                loose.extend_from_slice(&payload_len.to_le_bytes());
                loose.extend_from_slice(&compressed);
                Ok(Some(loose))
            }
        }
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
}

fn load_pair(id: &str, pack_path: &Path, index_path: &Path) -> Result<LoadedPack, StorageError> {
    let file = PackFile::open(pack_path)?;
    let bytes = fs::read(index_path)?;
    let index = PackIndex::decode(&bytes, file.len())?;
    if index.pack_checksum != file.checksum() {
        return Err(corrupt("index checksum does not match the pack"));
    }
    if (file.version() == PACK_VERSION_V1 && index.version != INDEX_VERSION_V1)
        || (file.version() == PACK_VERSION_V2 && index.version != INDEX_VERSION_V2)
    {
        return Err(corrupt("pack and index versions do not match"));
    }
    Ok(LoadedPack {
        id: id.to_owned(),
        index,
        file,
        index_path: index_path.to_path_buf(),
    })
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

/// Reject a delta payload length above [`MAX_DELTA_PAYLOAD_LEN`] before the
/// decompressor allocates `len` bytes of output capacity.
pub(crate) fn check_delta_payload_len(len: u32) -> Result<(), StorageError> {
    if len > MAX_DELTA_PAYLOAD_LEN {
        return Err(corrupt(format!(
            "delta payload_len {len} exceeds maximum {MAX_DELTA_PAYLOAD_LEN}"
        )));
    }
    Ok(())
}

fn read_u32(bytes: &[u8], at: usize) -> Result<[u8; 4], StorageError> {
    bytes
        .get(at..at + 4)
        .ok_or_else(|| corrupt("truncated header"))?
        .try_into()
        .map_err(|_| corrupt("truncated header"))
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

    #[test]
    fn delta_payload_len_cap_boundaries() {
        assert!(check_delta_payload_len(0).is_ok());
        assert!(check_delta_payload_len(MAX_DELTA_PAYLOAD_LEN).is_ok());
        for len in [MAX_DELTA_PAYLOAD_LEN + 1, u32::MAX] {
            let error = check_delta_payload_len(len).unwrap_err();
            assert!(
                matches!(error, StorageError::PackCorrupt(_)),
                "len {len}: {error:?}"
            );
            assert!(
                error.to_string().contains("exceeds maximum"),
                "len {len}: {error}"
            );
        }
    }
}
