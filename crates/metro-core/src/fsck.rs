use std::collections::{BTreeSet, HashSet};
use std::fs;
use std::path::Path;

use metro_domain::{LineId, Object, ObjectId};
use metro_storage::ObjectStore;

use crate::error::CoreError;
use crate::index::Index;
use crate::refs::RefStore;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsckIssue {
    pub code: String,
    pub message: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FsckReport {
    pub errors: Vec<FsckIssue>,
    pub warnings: Vec<String>,
    pub unreachable: Vec<ObjectId>,
}

impl FsckReport {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }

    fn error(&mut self, code: &str, message: impl Into<String>) {
        self.errors.push(FsckIssue {
            code: code.to_owned(),
            message: message.into(),
        });
    }

    fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }
}

pub fn run(
    store: &ObjectStore,
    refs: &RefStore,
    metro_dir: &Path,
    index_path: &Path,
    index_next_path: &Path,
    line_id: LineId,
) -> Result<FsckReport, CoreError> {
    let mut report = FsckReport::default();

    let reference = match refs.read() {
        Ok(reference) => reference.unwrap_or(crate::refs::Ref::UNBORN),
        Err(error) => {
            report.error("ref", error.to_string());
            crate::refs::Ref::UNBORN
        }
    };

    let index = match Index::read(index_path, line_id) {
        Ok(index) => index,
        Err(error) => {
            report.error("index", error.to_string());
            Index::empty(line_id)
        }
    };
    if !index_path.is_file() {
        report.warn("index file is missing");
    }
    if index_next_path.is_file() {
        report.warn("index.next is pending; run metro recover");
    }

    let mut reachable = BTreeSet::new();
    let mut visited = HashSet::new();
    let mut stack = Vec::new();
    if !reference.head.is_zero() {
        stack.push(reference.head);
    }
    for entry in index.entries() {
        if !store.exists(entry.blob_id) {
            report.error(
                "index_missing_blob",
                format!(
                    "index entry {} points to missing {}",
                    entry.path, entry.blob_id
                ),
            );
        } else {
            reachable.insert(entry.blob_id);
        }
    }

    while let Some(id) = stack.pop() {
        if !visited.insert(id) {
            continue;
        }
        match store.read(id) {
            Ok(Object::Commit(commit)) => {
                reachable.insert(id);
                stack.push(commit.tree());
                for parent in commit.parents() {
                    stack.push(*parent);
                }
            }
            Ok(Object::Tree(tree)) => {
                reachable.insert(id);
                for entry in tree.entries() {
                    stack.push(entry.id);
                }
            }
            Ok(Object::Blob(_)) => {
                reachable.insert(id);
            }
            Err(error) => {
                report.error("object", format!("{id}: {error}"));
            }
        }
    }

    let all_objects = store.list_object_ids()?;
    for id in all_objects {
        if !reachable.contains(&id) {
            report.unreachable.push(id);
        }
        if let Err(error) = store.verify(id) {
            report.error("corrupt_object", format!("{id}: {error}"));
        }
    }

    for path in store.list_temp_files()? {
        report.warn(format!("leftover object temp file: {}", path.display()));
    }
    let metro_tmp = metro_dir.join("tmp");
    if metro_tmp.is_dir() {
        for entry in fs::read_dir(metro_tmp)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                report.warn(format!("leftover temp file: {}", entry.path().display()));
            }
        }
    }

    if crate::audit::has_incomplete_tail(metro_dir) {
        report.warn("audit log has an incomplete trailing record");
    }

    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Repository;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-fsck-test-{}-{}",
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

    fn repo(dir: &TestDir) -> Repository {
        Repository::init(dir.0.as_path(), "Test", "test@example.com").unwrap()
    }

    fn commit_one(repo: &Repository, dir: &TestDir) -> ObjectId {
        fs::write(dir.0.join("hello.txt"), b"hello\n").unwrap();
        repo.stage_file("hello.txt").unwrap();
        repo.commit("first").unwrap()
    }

    #[test]
    fn healthy_repository_has_no_errors() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        let report = repo.fsck().unwrap();
        assert!(report.ok(), "errors: {:?}", report.errors);
        assert!(report.unreachable.is_empty());
    }

    #[test]
    fn detects_corrupt_object() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        let blob = repo.read_index().unwrap().entries()[0].blob_id;
        let path = repo.store().object_path(blob);
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&path, bytes).unwrap();
        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report
            .errors
            .iter()
            .any(|issue| issue.code == "corrupt_object"));
    }

    #[test]
    fn detects_missing_head_object() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        let reference = repo.ref_state().unwrap();
        repo.refs()
            .write(
                Some(reference),
                crate::refs::Ref {
                    head: ObjectId::from_bytes([9; 32]),
                    generation: reference.generation + 1,
                },
            )
            .unwrap();
        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report.errors.iter().any(|issue| issue.code == "object"));
    }

    #[test]
    fn reports_unreachable_objects_without_failing() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        let orphan = repo
            .store()
            .write(&Object::Blob(metro_domain::Blob::new(b"orphan".to_vec())))
            .unwrap();
        let report = repo.fsck().unwrap();
        assert!(report.ok(), "errors: {:?}", report.errors);
        assert!(report.unreachable.contains(&orphan));
    }

    #[test]
    fn reports_temp_files() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        fs::write(dir.0.join(".metro/objects/tmp/leftover.tmp"), b"x").unwrap();
        let report = repo.fsck().unwrap();
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("leftover object temp file")));
    }

    #[test]
    fn detects_corrupt_index() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        let path = repo.index_path();
        let mut bytes = fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&path, bytes).unwrap();
        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report.errors.iter().any(|issue| issue.code == "index"));
    }

    #[test]
    fn commit_writes_audit_record() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        let text = fs::read_to_string(dir.0.join(".metro/audit/log.jsonl")).unwrap();
        assert!(text.contains("\"action\":\"commit\""), "{text}");
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn warns_on_incomplete_audit_tail() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        commit_one(&repo, &dir);
        let path = dir.0.join(".metro/audit/log.jsonl");
        let mut text = fs::read_to_string(&path).unwrap();
        text.push_str("{\"ts\":1");
        fs::write(&path, text).unwrap();
        let report = repo.fsck().unwrap();
        assert!(report
            .warnings
            .iter()
            .any(|warning| warning.contains("audit log")));
    }
}
