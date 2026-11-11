//! Structural checkout tests.
//!
//! These assert *how* checkout does I/O (one write per file, one fsync per
//! directory) using process-global counters. They live in their own test binary
//! — and in a single test function — so that no other test's writes can leak
//! into the counters.

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use metro_core::Repository;
use metro_domain::{Blob, Object, ObjectId};
use metro_storage::profile::counters;

static COUNTER: AtomicU64 = AtomicU64::new(0);

/// The counters are global to the process, so tests in this file run one at a
/// time. Other test binaries are separate processes.
static TEST_LOCK: Mutex<()> = Mutex::new(());

fn serial() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().unwrap_or_else(|error| error.into_inner())
}

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "metro-checkout-fsync-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn init(dir: &TestDir) -> Repository {
    Repository::init(dir.0.as_path(), "Test", "test@example.com").unwrap()
}

fn write(dir: &TestDir, path: &str, contents: &str) {
    let full = dir.0.join(path);
    if let Some(parent) = full.parent() {
        fs::create_dir_all(parent).unwrap();
    }
    fs::write(full, contents.as_bytes()).unwrap();
}

/// Build a repository whose two commits differ in every file.
fn two_revisions(dir: &TestDir, files: usize, dirs: usize) -> (Repository, ObjectId) {
    let repo = init(dir);
    for index in 0..files {
        write(dir, &format!("d{}/f{index}.txt", index % dirs), "v1\n");
    }
    repo.add_paths(&[".".to_owned()]).unwrap();
    let v1 = repo.commit("v1").unwrap();
    for index in 0..files {
        write(dir, &format!("d{}/f{index}.txt", index % dirs), "v2\n");
    }
    repo.add_paths(&[".".to_owned()]).unwrap();
    repo.commit("v2").unwrap();
    (repo, v1)
}

#[test]
fn checkout_writes_each_file_once_and_fsyncs_directories_once() {
    let _serial = serial();
    // 400 files across 20 directories. `drop_caches` is not needed: we assert
    // syscall-shaped structure, not wall time.
    let dir = TestDir::new();
    let (repo, v1) = two_revisions(&dir, 400, 20);

    counters::reset();
    repo.checkout_force(&v1.to_hex()).unwrap();
    let files = counters::get(counters::WORKTREE_FILES);
    let dir_syncs = counters::get(counters::WORKTREE_DIR_FSYNC);
    let file_syncs = counters::get(counters::FILE_FSYNC);

    assert_eq!(files, 400, "every target file is written exactly once");
    assert_eq!(
        dir_syncs, 20,
        "one directory fsync per touched directory (not per file)"
    );
    assert_eq!(
        file_syncs, 1,
        "only the index is fsynced; worktree files never are"
    );

    // Repository stays healthy after the batched checkout.
    assert!(repo.fsck().unwrap().ok());
}

#[test]
fn checkout_syncs_the_repository_root_and_subdirectories() {
    let _serial = serial();
    let dir = TestDir::new();
    let repo = init(&dir);
    write(&dir, "a/one.txt", "1\n");
    write(&dir, "b/two.txt", "2\n");
    write(&dir, "root.txt", "3\n");
    repo.add_paths(&[".".to_owned()]).unwrap();
    let v1 = repo.commit("v1").unwrap();
    write(&dir, "a/one.txt", "1b\n");
    write(&dir, "b/two.txt", "2b\n");
    write(&dir, "root.txt", "3b\n");
    repo.add_paths(&[".".to_owned()]).unwrap();
    repo.commit("v2").unwrap();

    counters::reset();
    repo.checkout_force(&v1.to_hex()).unwrap();
    assert_eq!(
        counters::get(counters::WORKTREE_DIR_FSYNC),
        3,
        "a, b and the repository root"
    );
    assert_eq!(counters::get(counters::FILE_FSYNC), 1);
    assert_eq!(counters::get(counters::WORKTREE_FILES), 3);
}

#[test]
fn checkout_does_not_delete_untracked_files() {
    let _serial = serial();
    let dir = TestDir::new();
    let (repo, v1) = two_revisions(&dir, 40, 4);
    fs::write(dir.0.join("keep.txt"), b"keep\n").unwrap();
    fs::create_dir_all(dir.0.join("d0/sub")).unwrap();
    fs::write(dir.0.join("d0/sub/keep2.txt"), b"keep\n").unwrap();

    repo.checkout_force(&v1.to_hex()).unwrap();
    assert_eq!(fs::read(dir.0.join("keep.txt")).unwrap(), b"keep\n");
    assert_eq!(fs::read(dir.0.join("d0/sub/keep2.txt")).unwrap(), b"keep\n");
    let status = repo.status().unwrap();
    assert!(status.untracked.contains(&"keep.txt".to_owned()));
    assert!(status.untracked.contains(&"d0/sub/keep2.txt".to_owned()));
}

#[test]
fn checkout_writes_blob_content_exactly() {
    let _serial = serial();
    let dir = TestDir::new();
    let repo = init(&dir);
    let payload = vec![7u8; 64 * 1024];
    write(&dir, "a/data.bin", "");
    fs::write(dir.0.join("a/data.bin"), &payload).unwrap();
    repo.add_paths(&[".".to_owned()]).unwrap();
    let v1 = repo.commit("v1").unwrap();
    // Replace with something else so checkout has to restore the payload.
    fs::write(dir.0.join("a/data.bin"), b"other").unwrap();
    repo.add_paths(&[".".to_owned()]).unwrap();
    repo.commit("v2").unwrap();

    repo.checkout_force(&v1.to_hex()).unwrap();
    assert_eq!(fs::read(dir.0.join("a/data.bin")).unwrap(), payload);
    // The object store still verifies.
    let blob = Object::Blob(Blob::new(payload.clone()));
    let id = metro_format::object_id(&metro_format::encode_object(&blob).unwrap());
    assert!(repo.store().verify(id).is_ok());
}
