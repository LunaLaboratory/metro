#![cfg(feature = "fault")]

use std::fs;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

use metro_core::Repository;
use metro_test_support::{clear, install, FaultPoint};

static COUNTER: AtomicU64 = AtomicU64::new(0);

struct TestDir(PathBuf);

impl TestDir {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "metro-fault-test-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn check(point: FaultPoint) {
    let dir = TestDir::new();
    let repo = Repository::init(dir.path(), "Test", "test@example.com").unwrap();
    fs::write(dir.path().join("hello.txt"), b"hello\n").unwrap();
    repo.stage_file("hello.txt").unwrap();

    let plan = install(point);
    let result = repo.commit("first");
    clear();
    assert!(result.is_err(), "commit should fail at {point:?}");
    assert!(plan.fired(), "fault should fire at {point:?}");

    let report = repo.fsck().unwrap();
    assert!(report.ok(), "fsck errors at {point:?}: {:?}", report.errors);

    repo.recover().unwrap();
    let report = repo.fsck().unwrap();
    assert!(
        report.ok(),
        "fsck errors after recover at {point:?}: {:?}",
        report.errors
    );
}

#[test]
fn every_persistence_boundary_recovers_to_a_consistent_repository() {
    for point in [
        FaultPoint::ObjectBeforeRename,
        FaultPoint::ObjectAfterRename,
        FaultPoint::BeforeIndexNextWrite,
        FaultPoint::AfterIndexNextWrite,
        FaultPoint::BeforeRefReplace,
        FaultPoint::AfterRefReplace,
        FaultPoint::BeforeIndexApply,
        FaultPoint::AfterIndexApply,
    ] {
        check(point);
    }
}
