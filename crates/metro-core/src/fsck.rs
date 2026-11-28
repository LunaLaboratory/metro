use std::collections::BTreeSet;
use std::path::Path;

use metro_domain::{LineId, ObjectId};
use metro_storage::ObjectStore;

use crate::error::CoreError;
use crate::reachability::{self, LineSnapshot, ReachabilityError, Roots};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FsckIssue {
    pub code: String,
    pub message: String,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FsckStats {
    pub objects: usize,
    pub commits: usize,
    pub trees: usize,
    pub chunk_lists: usize,
    pub blobs: usize,
    pub header_reads: usize,
    pub full_hashes: usize,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FsckReport {
    pub errors: Vec<FsckIssue>,
    pub warnings: Vec<String>,
    pub unreachable: Vec<ObjectId>,
    pub stats: FsckStats,
}

impl FsckReport {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }

    pub(crate) fn error(&mut self, code: &str, message: impl Into<String>) {
        self.errors.push(FsckIssue {
            code: code.to_owned(),
            message: message.into(),
        });
    }

    pub(crate) fn warn(&mut self, message: impl Into<String>) {
        self.warnings.push(message.into());
    }
}

fn add_analysis_errors(report: &mut FsckReport, errors: &[ReachabilityError]) {
    for issue in errors {
        report.error(issue.code, issue.message.clone());
    }
}

/// Warnings that describe a line's local state (not its object graph).
fn line_warnings(snapshot: &LineSnapshot, label: &str) -> Vec<String> {
    let mut warnings = Vec::new();
    if snapshot.index_missing {
        warnings.push(format!("{label}: index file is missing"));
    }
    if snapshot.index_next_pending {
        warnings.push(format!("{label}: index.next is pending; run metro recover"));
    }
    if let (Some(head), Some(index_head)) = (snapshot.head, snapshot.index_head) {
        if !head.is_zero() && index_head != head {
            warnings.push(format!(
                "{label}: index head {index_head} does not match ref head {head}"
            ));
        }
    }
    if let (Some(generation), Some(index_generation)) =
        (snapshot.head_generation, snapshot.index_generation)
    {
        if generation != index_generation {
            warnings.push(format!(
                "{label}: index generation {index_generation} does not match ref generation {generation}"
            ));
        }
    }
    warnings
}

/// Verify every object exactly once, in a single read, and keep the decoded
/// commit/tree/chunk-list graph plus blob lengths for reachability.
fn verify_objects(
    store: &ObjectStore,
    report: &mut FsckReport,
) -> Result<(Vec<ObjectId>, reachability::VerifiedObjects), CoreError> {
    let ids = store.list_object_ids()?;
    let mut cache = reachability::VerifiedObjects::default();
    for id in &ids {
        report.stats.full_hashes += 1;
        match store.verify_and_decode(*id) {
            Ok(verified) => cache.insert(
                *id,
                verified.object_type,
                verified.object,
                verified.payload_len,
            ),
            Err(error) => report.error("corrupt_object", format!("{id}: {error}")),
        }
    }
    report.stats.objects = ids.len();
    // `walk_cached` reads types from this cache, so every object's header was
    // read exactly once in the loop above.
    report.stats.header_reads = ids.len();
    Ok((ids, cache))
}

/// Report every object that a keep-set does not reach. Deterministic because
/// `list_object_ids` is sorted.
fn mark_unreachable(ids: &[ObjectId], reachable: &BTreeSet<ObjectId>, report: &mut FsckReport) {
    for id in ids {
        if !reachable.contains(id) {
            report.unreachable.push(*id);
        }
    }
}

fn merge_walk_stats(report: &mut FsckReport, analysis: &reachability::Reachability) {
    report.stats.commits = analysis.stats.commits;
    report.stats.trees = analysis.stats.trees;
    report.stats.chunk_lists = analysis.stats.chunk_lists;
    report.stats.blobs = analysis.stats.blobs;
    report.stats.header_reads = analysis.stats.header_reads;
}

fn add_file_warnings(metro_dir: &Path, report: &mut FsckReport) -> Result<(), CoreError> {
    for path in crate::worktree::list_temp_files(metro_dir)? {
        report.warn(format!("leftover temp file: {}", path.display()));
    }
    if crate::audit::has_incomplete_tail(metro_dir) {
        report.warn("audit log has an incomplete trailing record");
    }
    let audit = crate::audit::verify(metro_dir);
    if let Some(first) = audit.errors.first() {
        report.error("audit_chain", format!("audit log: {first}"));
    }
    Ok(())
}

/// Check a single line (the current line of a repository handle).
pub fn run(
    store: &ObjectStore,
    metro_dir: &Path,
    line_id: LineId,
    max_path_bytes: usize,
) -> Result<FsckReport, CoreError> {
    let label = line_id.to_hex();
    let mut report = FsckReport::default();
    let (ids, cache) = verify_objects(store, &mut report)?;
    let snapshot = reachability::snapshot_line_cached(&cache, metro_dir, line_id, &label);
    for warning in line_warnings(&snapshot, &label) {
        report.warn(warning);
    }

    let analysis = reachability::walk_cached(&cache, &snapshot.roots, max_path_bytes);
    add_analysis_errors(&mut report, &analysis.errors);
    merge_walk_stats(&mut report, &analysis);
    // Every object was verified once; keep the fsck counters exact.
    report.stats.objects = ids.len();
    report.stats.header_reads = ids.len();

    // An unreadable ref means "we do not know what is reachable"; reporting an
    // unreachable list then would be misleading (and gc would refuse anyway).
    if snapshot.head.is_some() {
        mark_unreachable(&ids, &analysis.reachable, &mut report);
    }
    add_file_warnings(metro_dir, &mut report)?;
    Ok(report)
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

/// Check every line, tag and tombstone in the repository.
///
/// Reachability comes from [`reachability::walk`] over the same root set that
/// `gc` uses, so `fsck --all-lines` and `gc --dry-run` can never disagree
/// (BUG-0012).
pub fn run_all(
    store: &ObjectStore,
    metro_dir: &Path,
    inputs: &reachability::RootInputs<'_>,
    max_path_bytes: usize,
) -> Result<FsckReport, CoreError> {
    let mut merged = FsckReport::default();
    let (ids, cache) = verify_objects(store, &mut merged)?;
    let mut warnings = BTreeSet::new();
    let mut roots = Roots::default();
    let mut refs_readable = true;

    for (id, name) in inputs.lines {
        let snapshot = reachability::snapshot_line_cached(&cache, metro_dir, *id, name);
        for warning in line_warnings(&snapshot, name) {
            warnings.insert(warning);
        }
        roots.errors.extend(snapshot.roots.errors);
        roots.entries.extend(snapshot.roots.entries);
        refs_readable &= snapshot.head.is_some();
    }

    // Tags and tombstones must point at commits. Their heads are roots either
    // way, so a corrupt tag cannot make an object look deletable.
    for (name, head) in inputs.tags {
        match store.read(*head) {
            Ok(metro_domain::Object::Commit(_)) => {}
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
    for (id, head) in inputs.tombstones {
        match store.read(*head) {
            Ok(metro_domain::Object::Commit(_)) => {}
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
    let meta = reachability::meta_roots(inputs);
    roots.entries.extend(meta.entries);
    roots.errors.extend(meta.errors);

    let analysis = reachability::walk_cached(&cache, &roots, max_path_bytes);
    add_analysis_errors(&mut merged, &analysis.errors);
    merge_walk_stats(&mut merged, &analysis);
    merged.stats.objects = ids.len();
    merged.stats.header_reads = ids.len();

    if refs_readable {
        mark_unreachable(&ids, &analysis.reachable, &mut merged);
    }
    add_file_warnings(metro_dir, &mut merged)?;

    merged.warnings.extend(warnings);
    add_pack_problems(&mut merged, store)?;
    Ok(merged)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Repository;
    use metro_domain::Object;
    use metro_test_support::StoreWriteExt;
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

        // A small stack makes an accidental recursive walk fail fast. Newer
        // Rust debug frames are larger than the original 256 KiB guess, so
        // 1 MiB still fails loudly for recursion over 2,000 commits while
        // leaving room for the iterative walk and its decoded cache.
        let report = std::thread::Builder::new()
            .stack_size(1024 * 1024)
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
        // A corrupt blob that HEAD's tree still references is reachable; gc /
        // prune must not treat it as deletable garbage.
        assert!(
            !report.unreachable.contains(&blob),
            "{:?}",
            report.unreachable
        );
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
