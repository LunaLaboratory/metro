//! Low-level write primitives owned by the write boundary (V5).
//!
//! `metro-storage` is the read-only physical layer: it decodes objects, loads
//! packs and answers queries. Everything that creates, replaces, fsyncs or
//! locks a file lives here so `metro-core` can only write through `metro-vrw`.
//!
//! Functions return `metro_storage::StorageError` on purpose: callers already
//! map that error to `CoreError`, and the primitives are byte-oriented.

use std::collections::BTreeSet;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fs4::fs_std::FileExt;

use metro_storage::profile;
use metro_storage::{Durability, StorageError};

/// Worktree temp files use a hidden prefix that the worktree walker ignores
/// (`is_ignored_name` skips `.metro*`). A crash can therefore leave a temp file
/// without polluting `status`; `fsck --prune-temp` removes it.
pub const WORKTREE_TEMP_PREFIX: &str = ".metro-tmp-";

static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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
        metro_storage::fault::hit(metro_storage::fault::FaultPoint::AtomicWriteBeforeRename)?;
        match rename_with_retry(&temp, path) {
            Ok(()) => {
                #[cfg(feature = "fault")]
                metro_storage::fault::hit(
                    metro_storage::fault::FaultPoint::AtomicWriteAfterRename,
                )?;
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
        if let Err(error) =
            metro_storage::fault::hit(metro_storage::fault::FaultPoint::AtomicWriteBeforeRename)
        {
            let _ = fs::remove_file(&temp);
            return Err(error);
        }
        match rename_with_retry(&temp, path) {
            Ok(()) => {
                #[cfg(feature = "fault")]
                metro_storage::fault::hit(
                    metro_storage::fault::FaultPoint::AtomicWriteAfterRename,
                )?;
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
    metro_storage::fault::hit(metro_storage::fault::FaultPoint::AtomicReplaceBeforeRename)?;
    rename_with_retry(source, destination)?;
    #[cfg(feature = "fault")]
    metro_storage::fault::hit(metro_storage::fault::FaultPoint::AtomicReplaceAfterRename)?;
    if !durability.is_unsafe() {
        fsync_dir(parent)?;
    }
    Ok(())
}

/// Create the repository layout directories if they are missing.
///
/// This is a write, so it lives on the write side. `ObjectStore` no longer has
/// an `init_layout` method (V5).
pub fn init_layout(metro_dir: &Path) -> Result<(), StorageError> {
    fs::create_dir_all(metro_dir.join("objects").join("tmp"))?;
    fs::create_dir_all(metro_dir.join("locks"))?;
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

    /// Take a **shared** lock on an arbitrary lock file.
    ///
    /// Used as a read lease: addon sessions hold it shared, `gc` takes the same
    /// file exclusively so it cannot collect objects a running addon may read.
    pub fn acquire_shared_file(
        path: &Path,
        timeout: std::time::Duration,
    ) -> Result<Self, StorageError> {
        let start = std::time::Instant::now();
        loop {
            match Self::try_acquire_shared_file(path) {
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
        let file = Self::open_lock_file(path)?;
        match file.try_lock_exclusive() {
            Ok(()) => Ok(Self { file }),
            Err(error) if is_lock_busy(&error) => Err(StorageError::LockBusy),
            Err(error) => Err(error.into()),
        }
    }

    fn try_acquire_shared_file(path: &Path) -> Result<Self, StorageError> {
        let file = Self::open_lock_file(path)?;
        match file.try_lock_shared() {
            Ok(()) => Ok(Self { file }),
            Err(error) if is_lock_busy(&error) => Err(StorageError::LockBusy),
            Err(error) => Err(error.into()),
        }
    }

    fn open_lock_file(path: &Path) -> Result<File, StorageError> {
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

/// Fsync a file through a writable handle. `File::open` is read-only, and
/// `FlushFileBuffers` on Windows needs write access.
pub(crate) fn sync_file(path: &Path) -> Result<(), StorageError> {
    OpenOptions::new().write(true).open(path)?.sync_all()?;
    Ok(())
}

/// Atomically write an internal metadata file (session markers, leases).
///
/// Core code calls this instead of `atomic_write` directly so the write
/// boundary stays in `metro-vrw`.
pub fn write_internal_file(path: &Path, bytes: &[u8]) -> Result<(), StorageError> {
    atomic_write_with(path, bytes, Durability::Critical)
}

/// Remove a file. `NotFound` is success: internal markers are best effort.
pub fn remove_file(path: &Path) -> Result<(), StorageError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Remove a directory tree. `NotFound` is success.
pub fn remove_dir_all(path: &Path) -> Result<(), StorageError> {
    match fs::remove_dir_all(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// Move a directory tree (for example a branchline checkout into trash).
///
/// Destination parents are created; an existing destination is refused so a
/// retry never merges two checkouts. The source and destination must be on the
/// same filesystem (trash lives inside `.metro`).
pub fn rename_dir(source: &Path, destination: &Path) -> Result<(), StorageError> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    if destination.exists() {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!("destination already exists: {}", destination.display()),
        )
        .into());
    }
    if !source.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("source directory not found: {}", source.display()),
        )
        .into());
    }
    fs::rename(source, destination)?;
    Ok(())
}
