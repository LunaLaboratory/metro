use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use metro_domain::{LineId, Object, ObjectId, ObjectType, TreeEntryKind, MAX_TREE_DEPTH};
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

/// Add pack/index problems to a report. Called once per `fsck`, since
/// verifying a pack reads it end to end.
pub fn add_pack_problems(report: &mut FsckReport, store: &ObjectStore) -> Result<(), CoreError> {
    for problem in store.verify_packs()? {
        report.error("pack", problem);
    }
    for warning in store.pack_warnings()? {
        report.warn(warning);
    }
    let packed = store.packed_ids()?;
    if !packed.is_empty() {
        let duplicates = store
            .list_loose_object_ids()?
            .iter()
            .filter(|id| packed.contains(id))
            .count();
        if duplicates > 0 {
            report.warn(format!(
                "{duplicates} object(s) exist as both loose and packed copies; run `metro gc --prune-packed`"
            ));
        }
    }
    Ok(())
}

pub fn run(
    store: &ObjectStore,
    refs: &RefStore,
    metro_dir: &Path,
    index_path: &Path,
    index_next_path: &Path,
    line_id: LineId,
    max_path_bytes: usize,
) -> Result<FsckReport, CoreError> {
    let mut report = FsckReport::default();

    let mut ref_ok = true;
    let reference = match refs.read() {
        Ok(Some(reference)) => reference,
        Ok(None) => {
            report.error("ref", "ref file is missing");
            ref_ok = false;
            crate::refs::Ref::UNBORN
        }
        Err(error) => {
            report.error("ref", error.to_string());
            ref_ok = false;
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
        match Index::read(index_next_path, line_id) {
            Ok(_) => report.warn("index.next is pending; run metro recover"),
            Err(error) => report.error("index_next", error.to_string()),
        }
    }

    let mut reachable = BTreeSet::new();
    let mut visited = HashSet::new();
    if !reference.head.is_zero() && index.head != reference.head {
        report.warn(format!(
            "index head {} does not match ref head {}",
            index.head, reference.head
        ));
    }
    if index.index_generation != reference.generation {
        report.warn(format!(
            "index generation {} does not match ref generation {}",
            index.index_generation, reference.generation
        ));
    }
    if !reference.head.is_zero() {
        walk_commit(
            store,
            reference.head,
            max_path_bytes,
            &mut report,
            &mut reachable,
            &mut visited,
        );
    }
    for entry in index.entries() {
        // The type check only needs the header; only chunk lists are decoded
        // here (their chunk ids feed the reachability set).
        match store.object_type(entry.blob_id) {
            Ok(ObjectType::Blob) => {
                reachable.insert(entry.blob_id);
            }
            Ok(ObjectType::ChunkList) => match store.read(entry.blob_id) {
                Ok(Object::ChunkList(list)) => {
                    reachable.insert(entry.blob_id);
                    collect_chunklist(store, &list, &entry.path, &mut report, &mut reachable);
                }
                Ok(other) => report.error(
                    "index_entry_type",
                    format!(
                        "index entry {} points to {:?}, expected chunk list",
                        entry.path,
                        other.object_type()
                    ),
                ),
                Err(error) => report.error(
                    "index_missing_blob",
                    format!(
                        "index entry {} points to missing {}: {error}",
                        entry.path, entry.blob_id
                    ),
                ),
            },
            Ok(other) => report.error(
                "index_entry_type",
                format!(
                    "index entry {} points to {:?}, expected blob or chunk list",
                    entry.path, other
                ),
            ),
            Err(error) => report.error(
                "index_missing_blob",
                format!(
                    "index entry {} points to missing {}: {error}",
                    entry.path, entry.blob_id
                ),
            ),
        }
    }

    let all_objects = store.list_object_ids()?;
    for id in all_objects {
        if ref_ok && !reachable.contains(&id) {
            report.unreachable.push(id);
        }
        if let Err(error) = store.verify(id) {
            report.error("corrupt_object", format!("{id}: {error}"));
        }
    }

    for path in crate::worktree::list_temp_files(metro_dir)? {
        report.warn(format!("leftover temp file: {}", path.display()));
    }

    if crate::audit::has_incomplete_tail(metro_dir) {
        report.warn("audit log has an incomplete trailing record");
    }

    Ok(report)
}

fn collect_chunklist(
    store: &ObjectStore,
    list: &metro_domain::ChunkList,
    path: &str,
    report: &mut FsckReport,
    reachable: &mut BTreeSet<ObjectId>,
) {
    for chunk in list.chunks() {
        match store.read(chunk.id) {
            Ok(Object::Blob(blob)) => {
                if blob.bytes().len() as u64 != chunk.len {
                    report.error(
                        "chunk_length",
                        format!("{path}: chunk {} has an unexpected length", chunk.id),
                    );
                } else {
                    reachable.insert(chunk.id);
                }
            }
            Ok(other) => report.error(
                "chunk_type",
                format!("{path}: chunk {} is {:?}", chunk.id, other.object_type()),
            ),
            Err(error) => report.error("object", format!("{path}: {error}")),
        }
    }
}

fn walk_commit(
    store: &ObjectStore,
    root: ObjectId,
    max_path_bytes: usize,
    report: &mut FsckReport,
    reachable: &mut BTreeSet<ObjectId>,
    visited: &mut HashSet<ObjectId>,
) {
    // Commit history can be very long (the VM power-loss run reached ~11k
    // commits), so walk it with an explicit stack instead of recursion.
    let mut pending = vec![root];
    while let Some(id) = pending.pop() {
        if !visited.insert(id) {
            continue;
        }
        match store.read(id) {
            Ok(Object::Commit(commit)) => {
                reachable.insert(id);
                walk_tree(
                    store,
                    commit.tree(),
                    "",
                    0,
                    max_path_bytes,
                    report,
                    reachable,
                    visited,
                );
                for parent in commit.parents() {
                    if !visited.contains(parent) {
                        pending.push(*parent);
                    }
                }
            }
            Ok(other) => report.error(
                "ref_not_commit",
                format!("{id} is {:?}, expected commit", other.object_type()),
            ),
            Err(error) => report.error("object", format!("{id}: {error}")),
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_tree(
    store: &ObjectStore,
    id: ObjectId,
    prefix: &str,
    depth: usize,
    max_path_bytes: usize,
    report: &mut FsckReport,
    reachable: &mut BTreeSet<ObjectId>,
    visited: &mut HashSet<ObjectId>,
) {
    if depth > MAX_TREE_DEPTH {
        report.error("tree_depth", format!("tree depth exceeds {MAX_TREE_DEPTH}"));
        return;
    }
    if !visited.insert(id) {
        return;
    }
    match store.read(id) {
        Ok(Object::Tree(tree)) => {
            reachable.insert(id);
            for entry in tree.entries() {
                let path = if prefix.is_empty() {
                    entry.name.clone()
                } else {
                    format!("{prefix}/{}", entry.name)
                };
                if path.len() > max_path_bytes {
                    report.error("path_too_long", format!("{path}: {} bytes", path.len()));
                    continue;
                }
                match entry.kind {
                    TreeEntryKind::Tree => walk_tree(
                        store,
                        entry.id,
                        &path,
                        depth + 1,
                        max_path_bytes,
                        report,
                        reachable,
                        visited,
                    ),
                    TreeEntryKind::Blob => match store.object_type(entry.id) {
                        // The header is enough; every object's content hash is
                        // verified separately in the `list_object_ids` pass.
                        Ok(ObjectType::Blob) => {
                            reachable.insert(entry.id);
                        }
                        Ok(other) => report.error(
                            "tree_entry_type",
                            format!("{path}: expected blob, got {other:?}"),
                        ),
                        Err(error) => report.error("object", format!("{path}: {error}")),
                    },
                    TreeEntryKind::Mount => {
                        // The mounted repository may live in a separate object
                        // store (v0.2.2). Central packs are verified by the
                        // sideline merge, so only record the head here.
                        reachable.insert(entry.id);
                    }
                    TreeEntryKind::ChunkList => match store.read(entry.id) {
                        Ok(Object::ChunkList(list)) => {
                            reachable.insert(entry.id);
                            collect_chunklist(store, &list, &path, report, reachable);
                        }
                        Ok(other) => report.error(
                            "tree_entry_type",
                            format!("{path}: expected chunk list, got {:?}", other.object_type()),
                        ),
                        Err(error) => report.error("object", format!("{path}: {error}")),
                    },
                }
            }
        }
        Ok(other) => report.error(
            "expected_tree",
            format!("{id} is {:?}, expected tree", other.object_type()),
        ),
        Err(error) => report.error("object", format!("{id}: {error}")),
    }
}

pub fn run_all(
    store: &ObjectStore,
    metro_dir: &Path,
    lines: &[(LineId, String)],
    tags: &[(String, ObjectId)],
    tombstones: &[(String, ObjectId)],
    max_path_bytes: usize,
) -> Result<FsckReport, CoreError> {
    let mut merged = FsckReport::default();
    let mut warnings = BTreeSet::new();

    for (id, label) in lines {
        let refs = RefStore::new(metro_dir, *id);
        let index_path = metro_dir.join("lines").join(id.to_hex()).join("index");
        let index_next_path = metro_dir.join("lines").join(id.to_hex()).join("index.next");
        let report = run(
            store,
            &refs,
            metro_dir,
            &index_path,
            &index_next_path,
            *id,
            max_path_bytes,
        )?;
        for issue in report.errors {
            merged.errors.push(FsckIssue {
                code: issue.code,
                message: format!("{label}: {}", issue.message),
            });
        }
        for warning in report.warnings {
            warnings.insert(warning);
        }
    }

    // Tags and tombstones must point at commits.
    for (name, head) in tags {
        match store.read(*head) {
            Ok(Object::Commit(_)) => {}
            Ok(other) => merged.errors.push(FsckIssue {
                code: "tag_not_commit".to_owned(),
                message: format!("tag {name}: {head} is {:?}", other.object_type()),
            }),
            Err(error) => merged.errors.push(FsckIssue {
                code: "tag".to_owned(),
                message: format!("tag {name}: {head}: {error}"),
            }),
        }
    }
    for (id, head) in tombstones {
        match store.read(*head) {
            Ok(Object::Commit(_)) => {}
            Ok(other) => merged.errors.push(FsckIssue {
                code: "tombstone_not_commit".to_owned(),
                message: format!("tombstone {id}: {head} is {:?}", other.object_type()),
            }),
            Err(error) => merged.errors.push(FsckIssue {
                code: "tombstone".to_owned(),
                message: format!("tombstone {id}: {head}: {error}"),
            }),
        }
    }

    // Unreachable objects are relative to all lines, tags and tombstones.
    let mut reachable = BTreeSet::new();
    let mut visited = HashSet::new();
    let mut ignored = FsckReport::default();
    for (id, _) in lines {
        if let Ok(Some(reference)) = RefStore::new(metro_dir, *id).read() {
            if !reference.head.is_zero() {
                walk_commit(
                    store,
                    reference.head,
                    max_path_bytes,
                    &mut ignored,
                    &mut reachable,
                    &mut visited,
                );
            }
        }
    }
    for (_, head) in tags.iter().chain(tombstones.iter()) {
        if !head.is_zero() {
            walk_commit(
                store,
                *head,
                max_path_bytes,
                &mut ignored,
                &mut reachable,
                &mut visited,
            );
        }
    }
    for id in store.list_object_ids()? {
        if !reachable.contains(&id) {
            merged.unreachable.push(id);
        }
    }

    merged.warnings = warnings.into_iter().collect();
    add_pack_problems(&mut merged, store)?;
    Ok(merged)
}

/// Collect every object reachable from `roots` (commits, trees, blobs).
/// Missing objects are ignored; callers should run `fsck` first.
pub fn reachable_from(
    store: &ObjectStore,
    roots: &[ObjectId],
    max_path_bytes: usize,
) -> BTreeSet<ObjectId> {
    let mut report = FsckReport::default();
    let mut reachable = BTreeSet::new();
    let mut visited = HashSet::new();
    for root in roots {
        if root.is_zero() {
            continue;
        }
        match store.object_type(*root) {
            Ok(ObjectType::Commit) => walk_commit(
                store,
                *root,
                max_path_bytes,
                &mut report,
                &mut reachable,
                &mut visited,
            ),
            Ok(ObjectType::Tree) => walk_tree(
                store,
                *root,
                "",
                0,
                max_path_bytes,
                &mut report,
                &mut reachable,
                &mut visited,
            ),
            Ok(ObjectType::Blob) => {
                reachable.insert(*root);
            }
            Ok(ObjectType::ChunkList) => {
                reachable.insert(*root);
                if let Ok(Object::ChunkList(list)) = store.read(*root) {
                    for chunk in list.chunks() {
                        reachable.insert(chunk.id);
                    }
                }
            }
            _ => {}
        }
    }
    reachable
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
    fn handles_a_long_commit_chain_without_stack_overflow() {
        let dir = TestDir::new();
        let repo = repo(&dir);
        let head = commit_one(&repo, &dir);
        let tree = repo.head_commit().unwrap().unwrap().tree();
        let identity = metro_domain::Identity::new("Test", "test@example.com", 1, 0);
        let line_id = repo.line_id();
        let mut parent = head;
        for index in 0..2_000 {
            let next = metro_domain::Commit::new(
                vec![parent],
                tree,
                identity.clone(),
                identity.clone(),
                format!("chain {index}"),
                line_id,
            )
            .unwrap();
            parent = repo.store().write(&Object::Commit(next)).unwrap();
        }
        let reference = repo.ref_state().unwrap();
        repo.refs()
            .write(
                Some(reference),
                crate::refs::Ref {
                    head: parent,
                    generation: reference.generation + 1,
                },
            )
            .unwrap();

        // A small stack makes an accidental recursive walk fail fast.
        let report = std::thread::Builder::new()
            .stack_size(256 * 1024)
            .spawn(move || repo.fsck().unwrap())
            .unwrap()
            .join()
            .unwrap();
        assert!(report.ok(), "errors: {:?}", report.errors);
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
            .any(|warning| warning.contains("leftover temp file")));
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
