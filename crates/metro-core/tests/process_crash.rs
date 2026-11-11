#![cfg(feature = "fault")]

//! Process-level crash tests.
//!
//! The parent test prepares a repository and then re-executes this test binary
//! in a child process. The child installs an injector that abruptly exits
//! (no unwinding, no `Drop`, no further writes) at a specific persistence
//! boundary. The parent then verifies that `fsck` is happy, `recover` works,
//! and no user file was lost.
//!
//! This is not a power-loss test; it is the strongest deterministic crash test
//! that can run in a normal test suite.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use metro_core::Repository;
use metro_test_support::{install_abort, FaultPoint};

const CHILD_ENV: &str = "METRO_CRASH_CHILD";
const REPO_ENV: &str = "METRO_CRASH_REPO";
const POINT_ENV: &str = "METRO_CRASH_POINT";
const OP_ENV: &str = "METRO_CRASH_OP";
const REV_ENV: &str = "METRO_CRASH_REV";

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn points() -> [FaultPoint; 8] {
    [
        FaultPoint::ObjectBeforeRename,
        FaultPoint::ObjectAfterRename,
        FaultPoint::BeforeIndexNextWrite,
        FaultPoint::AfterIndexNextWrite,
        FaultPoint::BeforeRefReplace,
        FaultPoint::AfterRefReplace,
        FaultPoint::BeforeIndexApply,
        FaultPoint::AfterIndexApply,
    ]
}

fn parse_point(value: &str) -> FaultPoint {
    if value == FaultPoint::AtomicWriteBeforeRename.as_str() {
        return FaultPoint::AtomicWriteBeforeRename;
    }
    if value == FaultPoint::AtomicWriteAfterRename.as_str() {
        return FaultPoint::AtomicWriteAfterRename;
    }
    *points()
        .iter()
        .find(|point| point.as_str() == value)
        .unwrap_or_else(|| panic!("unknown fault point: {value}"))
}

fn temp_dir() -> PathBuf {
    let path = std::env::temp_dir().join(format!(
        "metro-process-crash-{}-{}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&path).unwrap();
    path
}

fn prepare(dir: &Path) -> Repository {
    let repo = Repository::init(dir, "Test", "test@example.com").unwrap();
    fs::write(dir.join("hello.txt"), b"hello\n").unwrap();
    repo.stage_file("hello.txt").unwrap();
    repo
}

fn spawn_child(operation: &str, point: FaultPoint, dir: &Path) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_entry", "--nocapture"])
        .env(CHILD_ENV, "1")
        .env(OP_ENV, operation)
        .env(REPO_ENV, dir)
        .env(POINT_ENV, point.as_str())
        .status()
        .unwrap();
    assert!(
        !status.success(),
        "child was expected to crash at {point:?} during {operation}"
    );
}

fn spawn_checkout_child(point: FaultPoint, dir: &Path, revision: &str) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_entry", "--nocapture"])
        .env(CHILD_ENV, "1")
        .env(OP_ENV, "checkout")
        .env(REPO_ENV, dir)
        .env(POINT_ENV, point.as_str())
        .env(REV_ENV, revision)
        .status()
        .unwrap();
    assert!(
        !status.success(),
        "child was expected to crash at {point:?} during checkout"
    );
}

#[test]
fn child_entry() {
    if std::env::var(CHILD_ENV).is_err() {
        return;
    }
    let dir = PathBuf::from(std::env::var(REPO_ENV).unwrap());
    let point = parse_point(&std::env::var(POINT_ENV).unwrap());
    let operation = std::env::var(OP_ENV).unwrap();
    let repo = Repository::open(&dir).unwrap();
    install_abort(point);
    match operation.as_str() {
        "commit" => {
            let _ = repo.commit("crash");
        }
        "add" => {
            fs::write(dir.join("second.txt"), b"second\n").unwrap();
            let _ = repo.add_paths(&["second.txt".to_owned()]);
        }
        "checkout" => {
            let revision = std::env::var(REV_ENV).unwrap();
            let _ = repo.checkout_force(&revision);
        }
        other => panic!("unknown operation: {other}"),
    }
    eprintln!("child reached the end without crashing at {point:?}");
    std::process::exit(0);
}

fn assert_recoverable(dir: &Path) {
    let repo = Repository::open(dir).unwrap();
    let report = repo.fsck().unwrap();
    assert!(
        report.ok(),
        "fsck errors before recover: {:?}",
        report.errors
    );
    repo.recover().unwrap();
    let report = repo.fsck().unwrap();
    assert!(
        report.ok(),
        "fsck errors after recover: {:?}",
        report.errors
    );
    assert!(
        dir.join("hello.txt").is_file(),
        "staged user file disappeared"
    );
}

#[test]
fn crash_at_every_commit_boundary_leaves_a_recoverable_repository() {
    for point in points() {
        let dir = temp_dir();
        prepare(&dir);
        spawn_child("commit", point, &dir);

        let repo = Repository::open(&dir).unwrap();
        let head = repo.head().unwrap();
        let landed = matches!(
            point,
            FaultPoint::AfterRefReplace
                | FaultPoint::BeforeIndexApply
                | FaultPoint::AfterIndexApply
        );
        if landed {
            assert!(
                !head.is_zero(),
                "commit landed but head is zero at {point:?}"
            );
        } else {
            assert!(head.is_zero(), "commit must not land at {point:?}");
        }
        drop(repo);

        assert_recoverable(&dir);
        let repo = Repository::open(&dir).unwrap();
        if landed {
            assert!(repo.head_commit().unwrap().is_some());
        }
        assert_eq!(repo.status().unwrap().untracked, Vec::<String>::new());
        let _ = fs::remove_dir_all(&dir);
    }
}

#[test]
fn crash_during_add_leaves_a_recoverable_repository() {
    let dir = temp_dir();
    prepare(&dir);
    spawn_child("add", FaultPoint::AtomicWriteBeforeRename, &dir);
    assert_recoverable(&dir);
    let repo = Repository::open(&dir).unwrap();
    assert!(repo.head().unwrap().is_zero());
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn crash_during_checkout_keeps_the_old_index_and_can_be_retried() {
    let dir = temp_dir();
    let repo = prepare(&dir);
    let first = repo.commit("first").unwrap();
    fs::write(dir.join("hello.txt"), b"changed\n").unwrap();
    repo.stage_file("hello.txt").unwrap();
    repo.commit("second").unwrap();
    // An untracked file must survive the crash and the retry.
    fs::write(dir.join("keep.txt"), b"keep\n").unwrap();
    drop(repo);

    spawn_checkout_child(FaultPoint::AtomicWriteAfterRename, &dir, &first.to_hex());

    let repo = Repository::open(&dir).unwrap();
    // The index is written after every file, so it still describes "second".
    assert_eq!(
        repo.read_index().unwrap().head,
        repo.ref_state().unwrap().head
    );
    assert!(repo.fsck().unwrap().ok());
    // The checkout was interrupted after at least one rename.
    let status = repo.status().unwrap();
    assert!(
        status.unstaged.iter().any(
            |entry| entry.path == "hello.txt" && entry.kind == metro_core::ChangeKind::Modified
        ),
        "expected hello.txt to be partially updated: {:?}",
        status.unstaged
    );
    assert_eq!(
        repo.status().unwrap().untracked,
        vec!["keep.txt".to_owned()]
    );

    // Retrying completes the checkout.
    repo.checkout_force(&first.to_hex()).unwrap();
    assert_eq!(
        fs::read_to_string(dir.join("hello.txt")).unwrap(),
        "hello\n"
    );
    assert!(dir.join("keep.txt").is_file(), "untracked file was removed");
    assert!(repo.fsck().unwrap().ok());
    let _ = fs::remove_dir_all(&dir);
}
