#![forbid(unsafe_code)]

//! Loose object storage for metro.
//!
//! Stored object layout (see `docs/FORMAT.md` §3):
//!
//! ```text
//! magic || type || version || payload_len || zstd(payload)
//! ```
//!
//! The header is kept uncompressed so `payload_len` can be checked before
//! decompression. Object IDs are computed over the uncompressed header+payload.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;

use fs4::fs_std::FileExt;
use metro_domain::{Object, ObjectId, ObjectType};
use metro_format::{
    decode_header, decode_object, encode_object, object_id, verify_object_id, FormatError,
    HEADER_LEN,
};

pub mod pack;

const COMPRESSION_LEVEL: i32 = 3;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Physical durability policy. `Unsafe` is opt-in and benchmark-only (D30).
/// It skips fsync, not atomic rename or integrity checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum Durability {
    #[default]
    Critical,
    Unsafe,
}

impl Durability {
    pub fn is_unsafe(self) -> bool {
        matches!(self, Self::Unsafe)
    }
}

/// Worktree temp files use a hidden prefix that the worktree walker ignores
/// (`is_ignored_name` skips `.metro*`). A crash can therefore leave a temp file
/// without polluting `status`; `fsck --prune-temp` removes it.
pub const WORKTREE_TEMP_PREFIX: &str = ".metro-tmp-";

/// Optional phase timing, enabled with `METRO_PROFILE=1`.
pub mod profile {
    use std::sync::atomic::{AtomicU64, AtomicU8, Ordering};
    use std::time::Duration;

    pub const ENCODE: usize = 0;
    pub const COMPRESS: usize = 1;
    pub const TEMP_WRITE: usize = 2;
    pub const FILE_SYNC: usize = 3;
    pub const RENAME: usize = 4;
    pub const DIR_SYNC: usize = 5;
    pub const ADD_READ: usize = 6;
    pub const TREE_BUILD: usize = 7;
    pub const STATUS_WALK: usize = 8;
    pub const STATUS_STAT: usize = 9;
    pub const STATUS_UNTRACKED: usize = 10;
    pub const FSCK: usize = 11;
    pub const READ_IO: usize = 12;
    pub const READ_DECOMPRESS: usize = 13;
    pub const READ_VERIFY: usize = 14;
    pub const VERIFY_OBJECTS: usize = 15;
    pub const STATUS_HEAD: usize = 16;
    pub const STATUS_STAGED: usize = 17;
    pub const STATUS_INDEX: usize = 18;
    pub const CHECKOUT_PREFLIGHT: usize = 19;
    pub const CHECKOUT_READ: usize = 20;
    pub const CHECKOUT_INDEX: usize = 21;
    pub const WRITE_DATA: usize = 22;
    pub const CHECKOUT_PATH: usize = 23;
    pub const CHECKOUT_DIRTY: usize = 24;
    pub const TOTAL: usize = 25;

    const NAMES: [&str; TOTAL] = [
        "write.encode",
        "write.compress",
        "write.temp",
        "write.file_sync",
        "write.rename",
        "write.dir_sync",
        "add.read",
        "commit.tree_build",
        "status.walk",
        "status.stat",
        "status.untracked",
        "fsck",
        "read.io",
        "read.decompress",
        "read.verify",
        "verify.objects",
        "status.head",
        "status.staged",
        "status.index",
        "checkout.preflight",
        "checkout.read",
        "checkout.index",
        "write.data",
        "checkout.path",
        "checkout.dirty",
    ];

    static ENABLED: AtomicU8 = AtomicU8::new(0);
    static COUNTERS: [AtomicU64; TOTAL] = [const { AtomicU64::new(0) }; TOTAL];

    pub fn enabled() -> bool {
        match ENABLED.load(Ordering::Relaxed) {
            1 => true,
            2 => false,
            _ => {
                let value = std::env::var_os("METRO_PROFILE").is_some();
                ENABLED.store(if value { 1 } else { 2 }, Ordering::Relaxed);
                value
            }
        }
    }

    pub fn add(slot: usize, duration: Duration) {
        if !enabled() || slot >= TOTAL {
            return;
        }
        COUNTERS[slot].fetch_add(duration.as_nanos() as u64, Ordering::Relaxed);
    }

    /// Start a phase timer when profiling is enabled.
    pub fn stamp() -> Option<std::time::Instant> {
        if enabled() {
            Some(std::time::Instant::now())
        } else {
            None
        }
    }

    pub fn since(slot: usize, start: Option<std::time::Instant>) {
        if let Some(start) = start {
            add(slot, start.elapsed());
        }
    }

    pub fn dump(label: &str) {
        if !enabled() {
            return;
        }
        eprintln!("[profile] {label}");
        for (slot, name) in NAMES.iter().enumerate() {
            let ns = COUNTERS[slot].load(Ordering::Relaxed);
            if ns > 0 {
                eprintln!("[profile]   {name}: {:.3} s", ns as f64 / 1e9);
            }
        }
        counters::dump();
    }

    /// Structural counters (call counts, not time). Used by tests and the
    /// performance gate to assert *how* work is done, e.g. that checkout
    /// fsyncs once per directory instead of once per file.
    pub mod counters {
        use std::sync::atomic::{AtomicU64, Ordering};

        pub const FILE_FSYNC: usize = 0;
        pub const DIR_FSYNC: usize = 1;
        pub const WORKTREE_FILES: usize = 2;
        pub const WORKTREE_DIR_FSYNC: usize = 3;
        pub const WORKTREE_STATS: usize = 4;
        pub const WORKTREE_HASHES: usize = 5;
        pub const BLOB_READS: usize = 6;

        const NAMES: [&str; TOTAL] = [
            "file_fsync",
            "dir_fsync",
            "worktree_files_written",
            "worktree_dir_fsync",
            "worktree_stats",
            "worktree_hashes",
            "blob_reads",
        ];
        const TOTAL: usize = 7;

        static COUNTERS: [AtomicU64; TOTAL] = [const { AtomicU64::new(0) }; TOTAL];

        pub fn inc(slot: usize) {
            if slot < TOTAL {
                COUNTERS[slot].fetch_add(1, Ordering::Relaxed);
            }
        }

        pub fn get(slot: usize) -> u64 {
            if slot < TOTAL {
                COUNTERS[slot].load(Ordering::Relaxed)
            } else {
                0
            }
        }

        pub fn reset() {
            for counter in COUNTERS.iter() {
                counter.store(0, Ordering::Relaxed);
            }
        }

        pub(super) fn dump() {
            for (slot, name) in NAMES.iter().enumerate() {
                eprintln!("[count] {name}: {}", get(slot));
            }
        }
    }
}

#[derive(Debug)]
pub enum StorageError {
    Io(io::Error),
    Format(FormatError),
    ObjectNotFound(ObjectId),
    PayloadTooLarge { len: usize, max: usize },
    CorruptObject(ObjectId),
    PackCorrupt(String),
    EmptyPack,
    LockBusy,
    Injected(&'static str),
}

impl From<io::Error> for StorageError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<FormatError> for StorageError {
    fn from(value: FormatError) -> Self {
        Self::Format(value)
    }
}

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Io(error) => write!(f, "i/o error: {error}"),
            Self::Format(error) => write!(f, "format error: {error}"),
            Self::ObjectNotFound(id) => write!(f, "object not found: {id}"),
            Self::PayloadTooLarge { len, max } => {
                write!(f, "payload too large: {len} > {max}")
            }
            Self::CorruptObject(id) => write!(f, "corrupt object: {id}"),
            Self::PackCorrupt(message) => write!(f, "corrupt pack: {message}"),
            Self::EmptyPack => f.write_str("nothing to pack"),
            Self::LockBusy => f.write_str("repository is busy (writer lock held)"),
            Self::Injected(point) => write!(f, "injected failure at {point}"),
        }
    }
}

impl std::error::Error for StorageError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => Some(error),
            Self::Format(error) => Some(error),
            _ => None,
        }
    }
}

/// Result of a single-read verification. `object` is `None` for blobs, whose
/// payload is not materialised; `payload_len` lets `fsck` check chunk lengths.
#[derive(Clone, Debug)]
pub struct VerifiedObject {
    pub object_type: ObjectType,
    pub object: Option<Object>,
    pub payload_len: u32,
}

#[derive(Debug)]
pub struct ObjectStore {
    metro_dir: PathBuf,
    max_object_size: u32,
    durability: Durability,
    pending_dirs: Mutex<BTreeSet<PathBuf>>,
    packs: Mutex<Option<pack::PackSet>>,
}

impl ObjectStore {
    pub fn new(metro_dir: impl Into<PathBuf>, max_object_size: u32) -> Self {
        Self::with_durability(metro_dir, max_object_size, Durability::Critical)
    }

    pub fn with_durability(
        metro_dir: impl Into<PathBuf>,
        max_object_size: u32,
        durability: Durability,
    ) -> Self {
        Self {
            metro_dir: metro_dir.into(),
            max_object_size,
            durability,
            pending_dirs: Mutex::new(BTreeSet::new()),
            packs: Mutex::new(None),
        }
    }

    pub fn durability(&self) -> Durability {
        self.durability
    }

    pub fn set_durability(&mut self, durability: Durability) {
        self.durability = durability;
    }

    pub fn metro_dir(&self) -> &Path {
        &self.metro_dir
    }

    pub fn max_object_size(&self) -> u32 {
        self.max_object_size
    }

    pub fn packs_dir(&self) -> PathBuf {
        self.metro_dir.join("packs")
    }

    pub fn init_layout(&self) -> Result<(), StorageError> {
        fs::create_dir_all(self.metro_dir.join("objects").join("tmp"))?;
        fs::create_dir_all(self.metro_dir.join("locks"))?;
        Ok(())
    }

    /// Drop the cached pack set so the next read scans `packs/` again.
    pub fn reload_packs(&self) -> Result<(), StorageError> {
        let loaded = pack::PackSet::load(&self.metro_dir, pack::LockMode::Shared)?;
        let mut cached = self
            .packs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cached = Some(loaded);
        Ok(())
    }

    /// Release the cached pack set (and its shared pack lock) without loading a
    /// replacement. Required before taking the exclusive maintenance lock from
    /// the same process.
    pub fn drop_packs(&self) {
        let mut cached = self
            .packs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *cached = None;
    }

    fn with_packs<T>(&self, f: impl FnOnce(&pack::PackSet) -> T) -> Result<T, StorageError> {
        let mut cached = self
            .packs
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if cached.is_none() {
            *cached = Some(pack::PackSet::load(
                &self.metro_dir,
                pack::LockMode::Shared,
            )?);
        }
        Ok(f(cached.as_ref().expect("pack set was just loaded")))
    }

    /// Problems found while loading packs (corrupt pairs, orphans).
    pub fn pack_warnings(&self) -> Result<Vec<String>, StorageError> {
        self.with_packs(|packs| packs.warnings())
    }

    /// Full pack verification for `fsck`.
    pub fn verify_packs(&self) -> Result<Vec<String>, StorageError> {
        self.with_packs(|packs| packs.verify())
    }

    /// Every object id currently stored in a (successfully loaded) pack.
    pub fn packed_ids(&self) -> Result<BTreeSet<ObjectId>, StorageError> {
        self.with_packs(|packs| packs.ids().collect())
    }

    /// Acquire the exclusive maintenance lock over `packs/`.
    pub fn lock_packs_exclusive(
        &self,
        timeout: std::time::Duration,
    ) -> Result<pack::PackLock, StorageError> {
        pack::PackLock::acquire_exclusive(&self.metro_dir, timeout)
    }

    /// Load the pack set without taking the shared lock (the caller already
    /// holds the exclusive maintenance lock).
    pub fn load_packs_unlocked(&self) -> Result<pack::PackSet, StorageError> {
        pack::PackSet::load(&self.metro_dir, pack::LockMode::None)
    }

    /// Number of loaded packs and packed objects.
    pub fn pack_summary(&self) -> Result<(usize, usize), StorageError> {
        self.with_packs(|packs| (packs.pack_count(), packs.object_count()))
    }

    pub fn object_path(&self, id: ObjectId) -> PathBuf {
        let hex = id.to_hex();
        self.metro_dir
            .join("objects")
            .join(&hex[..2])
            .join(&hex[2..])
    }

    pub fn exists(&self, id: ObjectId) -> bool {
        if self.object_path(id).is_file() {
            return true;
        }
        self.with_packs(|packs| packs.contains(id)).unwrap_or(false)
    }

    /// Read only the header and return the object type. Packed objects answer
    /// from index metadata without touching the pack file.
    pub fn object_type(&self, id: ObjectId) -> Result<ObjectType, StorageError> {
        let path = self.object_path(id);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                if let Some(object_type) = self.with_packs(|packs| packs.object_type(id))? {
                    return Ok(object_type);
                }
                return Err(StorageError::ObjectNotFound(id));
            }
            Err(error) => return Err(error.into()),
        };
        let mut header = [0u8; HEADER_LEN];
        file.read_exact(&mut header)?;
        Ok(decode_header(&header, self.max_object_size)?.object_type)
    }

    /// True if the object is present in a pack (loose or not).
    pub fn contains_packed(&self, id: ObjectId) -> Result<bool, StorageError> {
        self.with_packs(|packs| packs.contains(id))
    }

    /// Verify raw stored bytes (header + compressed payload) against `id`.
    /// Used before committing bytes to an immutable pack.
    pub fn verify_stored(&self, id: ObjectId, bytes: &[u8]) -> Result<Object, StorageError> {
        self.decode_stored(id, bytes)
    }

    /// Verify raw stored bytes without materialising the payload: streams the
    /// decompressed data into BLAKE3 and compares with `id`.
    pub fn verify_stored_only(&self, id: ObjectId, bytes: &[u8]) -> Result<(), StorageError> {
        let header = decode_header(bytes, self.max_object_size)?;
        if bytes.len() < HEADER_LEN {
            return Err(StorageError::CorruptObject(id));
        }
        let mut hasher = blake3::Hasher::new();
        hasher.update(&bytes[..HEADER_LEN]);
        let mut decoder = zstd::stream::read::Decoder::new(&bytes[HEADER_LEN..])
            .map_err(|_| StorageError::CorruptObject(id))?;
        // Stack buffer: this runs once per object (100k+ in `fsck`), so a heap
        // allocation per call is measurable.
        let mut buffer = [0u8; 16 * 1024];
        let mut total = 0u64;
        loop {
            let read = decoder
                .read(&mut buffer)
                .map_err(|_| StorageError::CorruptObject(id))?;
            if read == 0 {
                break;
            }
            total += read as u64;
            hasher.update(&buffer[..read]);
        }
        if total != u64::from(header.payload_len) {
            return Err(StorageError::CorruptObject(id));
        }
        if ObjectId::from_bytes(*hasher.finalize().as_bytes()) != id {
            return Err(StorageError::CorruptObject(id));
        }
        Ok(())
    }

    /// List all object IDs from loose storage and packs (union).
    pub fn list_object_ids(&self) -> Result<Vec<ObjectId>, StorageError> {
        let mut ids = self.list_loose_object_ids()?;
        ids.extend(self.with_packs(|packs| packs.ids().collect::<Vec<_>>())?);
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }

    /// List object IDs present as loose objects only.
    pub fn list_loose_object_ids(&self) -> Result<Vec<ObjectId>, StorageError> {
        let objects = self.metro_dir.join("objects");
        let mut ids = Vec::new();
        if !objects.is_dir() {
            return Ok(ids);
        }
        for entry in fs::read_dir(&objects)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let directory = entry.file_name().to_string_lossy().into_owned();
            if directory.len() != 2 || !is_hex(&directory) {
                continue;
            }
            for file in fs::read_dir(entry.path())? {
                let file = file?;
                if !file.file_type()?.is_file() {
                    continue;
                }
                let rest = file.file_name().to_string_lossy().into_owned();
                if rest.len() != 62 || !is_hex(&rest) {
                    continue;
                }
                if let Ok(id) = ObjectId::from_hex(&format!("{directory}{rest}")) {
                    ids.push(id);
                }
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// List leftover temp files under `objects/tmp`.
    pub fn list_temp_files(&self) -> Result<Vec<PathBuf>, StorageError> {
        let directory = self.metro_dir.join("objects").join("tmp");
        if !directory.is_dir() {
            return Ok(Vec::new());
        }
        let mut files = Vec::new();
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if entry.file_type()?.is_file() && name.ends_with(".tmp") {
                files.push(entry.path());
            }
        }
        files.sort();
        Ok(files)
    }

    pub fn write(&self, object: &Object) -> Result<ObjectId, StorageError> {
        self.write_internal(object, false)
    }

    /// Like `write`, but defers directory fsync until `flush_pending_dirs`.
    /// File data is still fsynced per object; only the directory entries are
    /// batched. Callers must flush before making objects reachable from a ref.
    pub fn write_deferred(&self, object: &Object) -> Result<ObjectId, StorageError> {
        self.write_internal(object, true)
    }

    /// Fsync all directories touched by `write_deferred` calls.
    pub fn flush_pending_dirs(&self) -> Result<(), StorageError> {
        let dirs: Vec<PathBuf> = {
            let mut pending = self
                .pending_dirs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if pending.is_empty() {
                return Ok(());
            }
            std::mem::take(&mut *pending).into_iter().collect()
        };
        if self.durability.is_unsafe() {
            return Ok(());
        }
        for dir in dirs {
            fsync_dir(&dir)?;
        }
        Ok(())
    }

    fn write_internal(&self, object: &Object, defer_dirs: bool) -> Result<ObjectId, StorageError> {
        let encode_start = profile::stamp();
        let raw = encode_object(object)?;
        profile::since(profile::ENCODE, encode_start);
        let id = object_id(&raw);
        let payload = &raw[HEADER_LEN..];
        if payload.len() > self.max_object_size as usize {
            return Err(StorageError::PayloadTooLarge {
                len: payload.len(),
                max: self.max_object_size as usize,
            });
        }

        let final_path = self.object_path(id);
        if final_path.is_file() {
            self.verify(id)?;
            return Ok(id);
        }

        let objects_dir = self.metro_dir.join("objects");
        let objects_existed = objects_dir.is_dir();
        self.init_layout()?;
        let parent = final_path.parent().ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "object path has no parent")
        })?;
        let fanout_existed = parent.is_dir();
        fs::create_dir_all(parent)?;

        let compress_start = profile::stamp();
        let compressed = zstd::bulk::compress(payload, COMPRESSION_LEVEL)?;
        profile::since(profile::COMPRESS, compress_start);
        let temp_start = profile::stamp();
        let temp = self.write_temp(&raw[..HEADER_LEN], &compressed)?;
        profile::since(profile::TEMP_WRITE, temp_start);

        #[cfg(feature = "fault")]
        crate::fault::hit(crate::fault::FaultPoint::ObjectBeforeRename)?;

        let rename_start = profile::stamp();
        match rename_with_retry(&temp, &final_path) {
            Ok(()) => {}
            Err(error) => {
                let _ = fs::remove_file(&temp);
                if final_path.is_file() {
                    self.verify(id)?;
                    return Ok(id);
                }
                return Err(error.into());
            }
        }
        profile::since(profile::RENAME, rename_start);
        #[cfg(feature = "fault")]
        crate::fault::hit(crate::fault::FaultPoint::ObjectAfterRename)?;
        if defer_dirs {
            let mut pending = self
                .pending_dirs
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            pending.insert(parent.to_path_buf());
            pending.insert(objects_dir.clone());
            if let Some(metro_dir) = objects_dir.parent() {
                pending.insert(metro_dir.to_path_buf());
            }
        } else if !self.durability.is_unsafe() {
            let dir_start = profile::stamp();
            fsync_dir(parent)?;
            profile::since(profile::DIR_SYNC, dir_start);
            // A newly created fanout directory is a new entry in `objects/`.
            // Without syncing the parent, a power loss can drop the directory
            // (and the object inside it) while the later, synced ref survives.
            if !fanout_existed {
                fsync_dir(&objects_dir)?;
                if !objects_existed {
                    if let Some(metro_dir) = objects_dir.parent() {
                        fsync_dir(metro_dir)?;
                    }
                }
            }
        }
        Ok(id)
    }

    /// Read the stored bytes (header + compressed payload) once.
    fn stored_bytes(&self, id: ObjectId) -> Result<Vec<u8>, StorageError> {
        let path = self.object_path(id);
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return self
                    .packed_bytes(id)?
                    .ok_or(StorageError::ObjectNotFound(id));
            }
            Err(error) => return Err(error.into()),
        };
        // Bound the allocation by the largest plausible stored object before
        // reading the whole file (zstd's worst-case expansion is < 1%).
        let max_payload = u64::from(self.max_object_size);
        let max_file = max_payload + max_payload / 128 + 1024;
        if metadata.len() > max_file {
            return Err(StorageError::CorruptObject(id));
        }
        let io_start = profile::stamp();
        let bytes = fs::read(&path)?;
        profile::since(profile::READ_IO, io_start);
        Ok(bytes)
    }

    pub fn read(&self, id: ObjectId) -> Result<Object, StorageError> {
        let bytes = self.stored_bytes(id)?;
        self.decode_stored(id, &bytes)
    }

    /// Decode a stored loose-object file image (header + compressed payload)
    /// and verify its content hash.
    fn decode_stored(&self, id: ObjectId, bytes: &[u8]) -> Result<Object, StorageError> {
        let header = decode_header(bytes, self.max_object_size)?;
        if bytes.len() < HEADER_LEN {
            return Err(StorageError::CorruptObject(id));
        }
        let compressed = &bytes[HEADER_LEN..];
        let limit = u64::from(header.payload_len);
        let decompress_start = profile::stamp();
        let mut decoder = zstd::stream::read::Decoder::new(compressed)
            .map_err(|_| StorageError::CorruptObject(id))?;
        let mut payload = Vec::new();
        decoder
            .by_ref()
            .take(limit + 1)
            .read_to_end(&mut payload)
            .map_err(|_| StorageError::CorruptObject(id))?;
        profile::since(profile::READ_DECOMPRESS, decompress_start);
        if payload.len() as u64 != limit {
            return Err(StorageError::CorruptObject(id));
        }

        let verify_start = profile::stamp();
        let mut raw = Vec::with_capacity(HEADER_LEN + payload.len());
        raw.extend_from_slice(&bytes[..HEADER_LEN]);
        raw.extend_from_slice(&payload);
        verify_object_id(id, &raw)?;
        let object = decode_object(&raw, self.max_object_size).map_err(StorageError::from)?;
        profile::since(profile::READ_VERIFY, verify_start);
        Ok(object)
    }

    /// Verify that `id` exists and its stored bytes hash to `id`, without
    /// materialising the object. `fsck` uses this for every object.
    pub fn verify(&self, id: ObjectId) -> Result<(), StorageError> {
        let bytes = self.stored_bytes(id)?;
        self.verify_stored_only(id, &bytes)
    }

    /// Verify an object with one read and return its type, decoded content for
    /// non-blob objects, and payload length for blobs.
    ///
    /// `fsck` uses this to verify every object exactly once and feed the
    /// decoded commit/tree/chunk-list graph into reachability.
    pub fn verify_and_decode(&self, id: ObjectId) -> Result<VerifiedObject, StorageError> {
        let bytes = self.stored_bytes(id)?;
        let header = decode_header(&bytes, self.max_object_size)?;
        if bytes.len() < HEADER_LEN {
            return Err(StorageError::CorruptObject(id));
        }
        let collect = header.object_type != ObjectType::Blob;
        let mut payload = if collect {
            Vec::with_capacity(header.payload_len as usize)
        } else {
            Vec::new()
        };
        let mut hasher = blake3::Hasher::new();
        hasher.update(&bytes[..HEADER_LEN]);
        let mut decoder = zstd::stream::read::Decoder::new(&bytes[HEADER_LEN..])
            .map_err(|_| StorageError::CorruptObject(id))?;
        let mut buffer = [0u8; 16 * 1024];
        let mut total = 0u64;
        loop {
            let read = decoder
                .read(&mut buffer)
                .map_err(|_| StorageError::CorruptObject(id))?;
            if read == 0 {
                break;
            }
            total += read as u64;
            hasher.update(&buffer[..read]);
            if collect {
                payload.extend_from_slice(&buffer[..read]);
            }
        }
        if total != u64::from(header.payload_len) {
            return Err(StorageError::CorruptObject(id));
        }
        if ObjectId::from_bytes(*hasher.finalize().as_bytes()) != id {
            return Err(StorageError::CorruptObject(id));
        }
        let object = if collect {
            let mut raw = Vec::with_capacity(HEADER_LEN + payload.len());
            raw.extend_from_slice(&bytes[..HEADER_LEN]);
            raw.extend_from_slice(&payload);
            Some(decode_object(&raw, self.max_object_size)?)
        } else {
            None
        };
        Ok(VerifiedObject {
            object_type: header.object_type,
            object,
            payload_len: header.payload_len,
        })
    }

    /// Raw stored bytes of a packed object, reloading packs once on a miss.
    fn packed_bytes(&self, id: ObjectId) -> Result<Option<Vec<u8>>, StorageError> {
        if let Some(bytes) = self.with_packs(|packs| packs.read(id))?? {
            return Ok(Some(bytes));
        }
        self.reload_packs()?;
        self.with_packs(|packs| packs.read(id))?
    }

    fn write_temp(&self, header: &[u8], compressed: &[u8]) -> Result<PathBuf, StorageError> {
        let dir = self.metro_dir.join("objects").join("tmp");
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
            if !self.durability.is_unsafe() {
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
}

/// Atomically write `bytes` to `path` using a temp file in the same directory.
///
/// This is used for config / ref / index. On Unix the parent directory is
/// fsynced after the rename. On Windows the directory fsync is a no-op.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    atomic_write_with(path, bytes, Durability::Critical)
}

/// `atomic_write` with an explicit durability policy.
///
/// `Unsafe` keeps temp + rename and skips file / directory fsync (D30).
pub fn atomic_write_with(
    path: &Path,
    bytes: &[u8],
    durability: Durability,
) -> Result<(), StorageError> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(parent)?;
    for _ in 0..100 {
        let temp = parent.join(format!(
            "{}-{}.tmp",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        let data_start = profile::stamp();
        file.write_all(bytes)?;
        profile::since(profile::WRITE_DATA, data_start);
        if !durability.is_unsafe() {
            let sync_start = profile::stamp();
            file.sync_all()?;
            profile::counters::inc(profile::counters::FILE_FSYNC);
            profile::since(profile::FILE_SYNC, sync_start);
        }
        #[cfg(feature = "fault")]
        crate::fault::hit(crate::fault::FaultPoint::AtomicWriteBeforeRename)?;
        match rename_with_retry(&temp, path) {
            Ok(()) => {
                #[cfg(feature = "fault")]
                crate::fault::hit(crate::fault::FaultPoint::AtomicWriteAfterRename)?;
                if !durability.is_unsafe() {
                    fsync_dir(parent)?;
                }
                return Ok(());
            }
            Err(error) => {
                let _ = fs::remove_file(&temp);
                return Err(error.into());
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temp file",
    )
    .into())
}

/// Write a worktree file via temp + rename, **without any fsync**.
///
/// `checkout` uses this: the worktree is a derived view, so per-file durability
/// is not required. The caller collects `touched` directories, fsyncs each once
/// (`fsync_directory`) and only then writes the index. A crash before that
/// leaves a partially updated worktree with the old index; `status` reports it
/// and `checkout` repairs it. Repository objects keep their own durability.
pub fn write_worktree_file(
    path: &Path,
    bytes: &[u8],
    touched: &mut BTreeSet<PathBuf>,
) -> Result<(), StorageError> {
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    fs::create_dir_all(parent)?;
    for _ in 0..100 {
        let temp = parent.join(format!(
            "{}{}-{}.tmp",
            WORKTREE_TEMP_PREFIX,
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let mut file = match OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        };
        let data_start = profile::stamp();
        file.write_all(bytes)?;
        profile::counters::inc(profile::counters::WORKTREE_FILES);
        profile::since(profile::WRITE_DATA, data_start);
        drop(file);
        #[cfg(feature = "fault")]
        if let Err(error) = crate::fault::hit(crate::fault::FaultPoint::AtomicWriteBeforeRename) {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        match rename_with_retry(&temp, path) {
            Ok(()) => {
                #[cfg(feature = "fault")]
                crate::fault::hit(crate::fault::FaultPoint::AtomicWriteAfterRename)?;
                touched.insert(parent.to_path_buf());
                return Ok(());
            }
            Err(error) => {
                let _ = fs::remove_file(&temp);
                return Err(error.into());
            }
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate a unique temp file",
    )
    .into())
}

/// Atomically replace `destination` with an already-written `source` file.
pub fn atomic_replace(source: &Path, destination: &Path) -> Result<(), StorageError> {
    atomic_replace_with(source, destination, Durability::Critical)
}

/// `atomic_replace` with an explicit durability policy (D30).
pub fn atomic_replace_with(
    source: &Path,
    destination: &Path,
    durability: Durability,
) -> Result<(), StorageError> {
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    #[cfg(feature = "fault")]
    crate::fault::hit(crate::fault::FaultPoint::AtomicReplaceBeforeRename)?;
    rename_with_retry(source, destination)?;
    #[cfg(feature = "fault")]
    crate::fault::hit(crate::fault::FaultPoint::AtomicReplaceAfterRename)?;
    if !durability.is_unsafe() {
        fsync_dir(parent)?;
    }
    Ok(())
}

/// Persistent, repo-wide writer lock.
///
/// The lock file is never unlinked. The OS releases the lock when the process
/// exits, so there is no stale-lock timeout and no `unlock` command.
pub struct WriterLock {
    file: File,
}

impl WriterLock {
    pub fn acquire(metro_dir: &Path) -> Result<Self, StorageError> {
        Self::acquire_timeout(metro_dir, std::time::Duration::ZERO)
    }

    /// Try to take the lock, retrying until `timeout` elapses.
    pub fn acquire_timeout(
        metro_dir: &Path,
        timeout: std::time::Duration,
    ) -> Result<Self, StorageError> {
        let path = metro_dir.join("locks").join("write.lock");
        Self::acquire_file(&path, timeout)
    }

    /// Take an arbitrary lock file (used for per-line locks). The parent
    /// directory is created if needed and the file is left in place.
    pub fn acquire_file(path: &Path, timeout: std::time::Duration) -> Result<Self, StorageError> {
        let start = std::time::Instant::now();
        loop {
            match Self::try_acquire_file(path) {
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

    fn try_acquire_file(path: &Path) -> Result<Self, StorageError> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path)?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Self { file }),
            Err(error) if is_lock_busy(&error) => Err(StorageError::LockBusy),
            Err(error) => Err(error.into()),
        }
    }
}

impl Drop for WriterLock {
    fn drop(&mut self) {
        let _ = self.file.unlock();
    }
}

pub(crate) fn is_lock_busy(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock || error.raw_os_error() == Some(33)
}

/// Windows virus scanners and indexers can hold a file briefly and make
/// `rename` fail with a sharing violation. Retry a few times before giving up.
pub(crate) fn rename_with_retry(source: &Path, destination: &Path) -> io::Result<()> {
    let mut last = None;
    for attempt in 0..5 {
        match fs::rename(source, destination) {
            Ok(()) => return Ok(()),
            Err(error) => {
                last = Some(error);
                if attempt < 4 {
                    std::thread::sleep(std::time::Duration::from_millis(20));
                }
            }
        }
    }
    Err(last.unwrap_or_else(|| io::Error::other("rename failed")))
}

fn is_hex(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[cfg(unix)]
pub(crate) fn fsync_dir(path: &Path) -> io::Result<()> {
    profile::counters::inc(profile::counters::DIR_FSYNC);
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
pub(crate) fn fsync_dir(_path: &Path) -> io::Result<()> {
    Ok(())
}

/// Fsync a directory whose entries changed (for example after deleting loose
/// objects). No-op where directory fsync is unavailable.
pub fn fsync_directory(path: &Path) -> Result<(), StorageError> {
    fsync_dir(path)?;
    Ok(())
}

/// `fsync_directory` with an explicit durability policy (D30).
pub fn fsync_directory_with(path: &Path, durability: Durability) -> Result<(), StorageError> {
    if durability.is_unsafe() {
        return Ok(());
    }
    fsync_directory(path)
}

#[cfg(feature = "fault")]
pub mod fault {
    use std::cell::RefCell;
    use std::rc::Rc;

    use crate::StorageError;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum FaultPoint {
        ObjectBeforeRename,
        ObjectAfterRename,
        AtomicWriteBeforeRename,
        AtomicWriteAfterRename,
        AtomicReplaceBeforeRename,
        AtomicReplaceAfterRename,
        BeforeRefReplace,
        AfterRefReplace,
        BeforeIndexNextWrite,
        AfterIndexNextWrite,
        BeforeIndexApply,
        AfterIndexApply,
        PackageAfterStaging,
        PackageAfterPublish,
        PackageAfterRegistry,
    }

    impl FaultPoint {
        pub const fn as_str(self) -> &'static str {
            match self {
                Self::ObjectBeforeRename => "object.before_rename",
                Self::ObjectAfterRename => "object.after_rename",
                Self::AtomicWriteBeforeRename => "atomic_write.before_rename",
                Self::AtomicWriteAfterRename => "atomic_write.after_rename",
                Self::AtomicReplaceBeforeRename => "atomic_replace.before_rename",
                Self::AtomicReplaceAfterRename => "atomic_replace.after_rename",
                Self::BeforeRefReplace => "ref.before_replace",
                Self::AfterRefReplace => "ref.after_replace",
                Self::BeforeIndexNextWrite => "index_next.before_write",
                Self::AfterIndexNextWrite => "index_next.after_write",
                Self::BeforeIndexApply => "index.before_apply",
                Self::AfterIndexApply => "index.after_apply",
                Self::PackageAfterStaging => "package.after_staging",
                Self::PackageAfterPublish => "package.after_publish",
                Self::PackageAfterRegistry => "package.after_registry",
            }
        }
    }

    pub trait FaultInjector {
        fn hit(&self, point: FaultPoint) -> Result<(), StorageError>;
    }

    thread_local! {
        static INJECTOR: RefCell<Option<Rc<dyn FaultInjector>>> = RefCell::new(None);
    }

    pub fn set_injector(injector: Option<Rc<dyn FaultInjector>>) {
        INJECTOR.with(|cell| {
            *cell.borrow_mut() = injector;
        });
    }

    pub fn clear() {
        set_injector(None);
    }

    pub fn hit(point: FaultPoint) -> Result<(), StorageError> {
        INJECTOR.with(|cell| match &*cell.borrow() {
            Some(injector) => injector.hit(point),
            None => Ok(()),
        })
    }

    /// Whether this thread has a fault injector installed. Parallel workers do
    /// not inherit thread-local injectors, so callers that need deterministic
    /// injection must stay single-threaded.
    pub fn is_active() -> bool {
        INJECTOR.with(|cell| cell.borrow().is_some())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metro_domain::{
        Blob, Commit, FileMode, Identity, LineId, Object, Tree, TreeEntry, TreeEntryKind,
    };
    use std::sync::atomic::{AtomicU64, Ordering};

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
        let hello = ObjectId::from_hex(
            "b3:5ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc",
        )
        .unwrap();
        let entry =
            TreeEntry::new("hello.txt", FileMode::Regular, TreeEntryKind::Blob, hello).unwrap();
        Object::Tree(Tree::new(vec![entry]).unwrap())
    }

    fn test_commit() -> Object {
        let tree = ObjectId::from_hex(
            "b3:e3559d2789346e3fd0809d4c747c331d40139d6b2d9b11edaa0178e1127a7bb2",
        )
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
        let written = pack::write_pack(&store.packs_dir(), &[id], |_| Ok(raw.clone())).unwrap();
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
        pack::write_pack(&store.packs_dir(), &[id], |_| Ok(raw.clone())).unwrap();
        assert_eq!(store.read(id).unwrap(), hello_blob());
    }

    #[test]
    fn loose_copy_wins_over_a_pack_copy() {
        let dir = TestDir::new();
        let store = store(&dir, 1 << 20);
        let id = store.write(&hello_blob()).unwrap();
        let raw = fs::read(store.object_path(id)).unwrap();
        let written = pack::write_pack(&store.packs_dir(), &[id], |_| Ok(raw.clone())).unwrap();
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
        atomic_write(&path, b"first").unwrap();
        atomic_write(&path, b"second").unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"second");
    }

    #[test]
    fn atomic_replace_moves_file() {
        let dir = TestDir::new();
        let source = dir.path().join("source");
        let destination = dir.path().join("destination");
        fs::write(&source, b"next").unwrap();
        atomic_replace(&source, &destination).unwrap();
        assert!(!source.exists());
        assert_eq!(fs::read(&destination).unwrap(), b"next");
    }

    #[test]
    fn writer_lock_is_exclusive_and_persistent() {
        let dir = TestDir::new();
        let metro = dir.path().join(".metro");
        let first = WriterLock::acquire(&metro).unwrap();
        assert!(matches!(
            WriterLock::acquire(&metro),
            Err(StorageError::LockBusy)
        ));
        drop(first);
        assert!(metro.join("locks/write.lock").is_file());
        let _second = WriterLock::acquire(&metro).unwrap();
    }
}
