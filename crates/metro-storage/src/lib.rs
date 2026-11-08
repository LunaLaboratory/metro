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

const COMPRESSION_LEVEL: i32 = 3;
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
    pub const TOTAL: usize = 16;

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
    }
}

#[derive(Debug)]
pub enum StorageError {
    Io(io::Error),
    Format(FormatError),
    ObjectNotFound(ObjectId),
    PayloadTooLarge { len: usize, max: usize },
    CorruptObject(ObjectId),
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

#[derive(Debug)]
pub struct ObjectStore {
    metro_dir: PathBuf,
    max_object_size: u32,
    pending_dirs: Mutex<BTreeSet<PathBuf>>,
}

impl ObjectStore {
    pub fn new(metro_dir: impl Into<PathBuf>, max_object_size: u32) -> Self {
        Self {
            metro_dir: metro_dir.into(),
            max_object_size,
            pending_dirs: Mutex::new(BTreeSet::new()),
        }
    }

    pub fn metro_dir(&self) -> &Path {
        &self.metro_dir
    }

    pub fn max_object_size(&self) -> u32 {
        self.max_object_size
    }

    pub fn init_layout(&self) -> Result<(), StorageError> {
        fs::create_dir_all(self.metro_dir.join("objects").join("tmp"))?;
        fs::create_dir_all(self.metro_dir.join("locks"))?;
        Ok(())
    }

    pub fn object_path(&self, id: ObjectId) -> PathBuf {
        let hex = id.to_hex();
        self.metro_dir
            .join("objects")
            .join(&hex[..2])
            .join(&hex[2..])
    }

    pub fn exists(&self, id: ObjectId) -> bool {
        self.object_path(id).is_file()
    }

    /// Read only the header and return the object type.
    pub fn object_type(&self, id: ObjectId) -> Result<ObjectType, StorageError> {
        let path = self.object_path(id);
        let mut file = match File::open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StorageError::ObjectNotFound(id))
            }
            Err(error) => return Err(error.into()),
        };
        let mut header = [0u8; HEADER_LEN];
        file.read_exact(&mut header)?;
        Ok(decode_header(&header, self.max_object_size)?.object_type)
    }

    /// List all object IDs with valid `objects/<2 hex>/<62 hex>` names.
    pub fn list_object_ids(&self) -> Result<Vec<ObjectId>, StorageError> {
        let objects = self.metro_dir.join("objects");
        if !objects.is_dir() {
            return Ok(Vec::new());
        }
        let mut ids = Vec::new();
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
        ids.sort();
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
        } else {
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

    pub fn read(&self, id: ObjectId) -> Result<Object, StorageError> {
        let path = self.object_path(id);
        let metadata = match fs::metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(StorageError::ObjectNotFound(id))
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

        let header = decode_header(&bytes, self.max_object_size)?;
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

    pub fn verify(&self, id: ObjectId) -> Result<(), StorageError> {
        self.read(id).map(|_| ())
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
            let sync_start = profile::stamp();
            file.sync_all()?;
            profile::since(profile::FILE_SYNC, sync_start);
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
        file.write_all(bytes)?;
        let sync_start = profile::stamp();
        file.sync_all()?;
        profile::since(profile::FILE_SYNC, sync_start);
        #[cfg(feature = "fault")]
        crate::fault::hit(crate::fault::FaultPoint::AtomicWriteBeforeRename)?;
        match rename_with_retry(&temp, path) {
            Ok(()) => {
                #[cfg(feature = "fault")]
                crate::fault::hit(crate::fault::FaultPoint::AtomicWriteAfterRename)?;
                fsync_dir(parent)?;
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
    let parent = destination
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "path has no parent"))?;
    #[cfg(feature = "fault")]
    crate::fault::hit(crate::fault::FaultPoint::AtomicReplaceBeforeRename)?;
    rename_with_retry(source, destination)?;
    #[cfg(feature = "fault")]
    crate::fault::hit(crate::fault::FaultPoint::AtomicReplaceAfterRename)?;
    fsync_dir(parent)?;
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

fn is_lock_busy(error: &io::Error) -> bool {
    error.kind() == io::ErrorKind::WouldBlock || error.raw_os_error() == Some(33)
}

/// Windows virus scanners and indexers can hold a file briefly and make
/// `rename` fail with a sharing violation. Retry a few times before giving up.
fn rename_with_retry(source: &Path, destination: &Path) -> io::Result<()> {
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
fn fsync_dir(path: &Path) -> io::Result<()> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
fn fsync_dir(_path: &Path) -> io::Result<()> {
    Ok(())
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
