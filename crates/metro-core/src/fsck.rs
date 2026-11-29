use std::collections::{BTreeSet, HashSet};
use std::path::Path;

use metro_domain::{LineId, Object, ObjectId, TreeEntryKind, MAX_TREE_DEPTH};
use metro_storage::ObjectStore;

use crate::error::CoreError;
use crate::reachability::{self, LineSnapshot, ReachabilityError, RootKind, Roots};
use crate::repository::Repository;
use crate::sideline::{self, Sidelines};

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

/// Collect the Mount entries of a verified commit's tree using the fsck cache.
/// No object is read again; the tree structure was already decoded.
fn mounts_in_tree(
    cache: &reachability::VerifiedObjects,
    tree_id: ObjectId,
    found: &mut BTreeSet<(String, ObjectId)>,
) {
    let mut visited = HashSet::new();
    collect_mounts(cache, tree_id, "", 0, &mut visited, found);
}

fn collect_mounts(
    cache: &reachability::VerifiedObjects,
    tree_id: ObjectId,
    prefix: &str,
    depth: usize,
    visited: &mut HashSet<ObjectId>,
    found: &mut BTreeSet<(String, ObjectId)>,
) {
    if depth > MAX_TREE_DEPTH || !visited.insert(tree_id) {
        return;
    }
    let Some(Object::Tree(tree)) = cache.objects.get(&tree_id) else {
        return;
    };
    for entry in tree.entries() {
        let path = if prefix.is_empty() {
            entry.name.clone()
        } else {
            format!("{prefix}/{}", entry.name)
        };
        match entry.kind {
            TreeEntryKind::Mount => {
                found.insert((path, entry.id));
            }
            TreeEntryKind::Tree => {
                collect_mounts(cache, entry.id, &path, depth + 1, visited, found)
            }
            _ => {}
        }
    }
}

fn head_tree(cache: &reachability::VerifiedObjects, head: ObjectId) -> Option<ObjectId> {
    match cache.objects.get(&head) {
        Some(Object::Commit(commit)) => Some(commit.tree()),
        _ => None,
    }
}

/// Verify every sideline Mount of the current trees (docs/LINES.md §5):
///
/// 1. the mount path exists in the worktree and contains `.metro_sideline`,
/// 2. the sideline repository opens and its HEAD equals the mount head,
/// 3. the central backup pack (`.metro/sidelines/<id>/objects`) contains every
///    object reachable from the mount head.
///
/// Problems are errors, not warnings. The function is only called when the
/// reachability walk actually saw a Mount, so repositories without sidelines
/// pay nothing.
fn add_mount_checks(
    report: &mut FsckReport,
    worktree_root: &Path,
    metro_dir: &Path,
    max_object_size: u32,
    max_path_bytes: usize,
    heads: &[ObjectId],
    cache: &reachability::VerifiedObjects,
) -> Result<(), CoreError> {
    let mut found = BTreeSet::new();
    for head in heads {
        if let Some(tree) = head_tree(cache, *head) {
            mounts_in_tree(cache, tree, &mut found);
        }
    }
    if found.is_empty() {
        return Ok(());
    }
    let registry = Sidelines::read(metro_dir)?;

    for (path, head) in found {
        let dir = match crate::worktree::safe_worktree_path(worktree_root, &path) {
            Ok(dir) => dir,
            Err(error) => {
                report.error("mount_path", format!("mount {path}: {error}"));
                continue;
            }
        };
        if !dir.join(sideline::SIDELINE_DIR).is_dir() {
            report.error(
                "mount_checkout",
                format!(
                    "mount {path}: {} does not contain {}",
                    dir.display(),
                    sideline::SIDELINE_DIR
                ),
            );
            continue;
        }
        let nested = match Repository::open_named(&dir, sideline::SIDELINE_DIR) {
            Ok(nested) => nested,
            Err(error) => {
                report.error(
                    "mount_open",
                    format!("mount {path}: cannot open sideline repository: {error}"),
                );
                continue;
            }
        };
        match nested.head() {
            Ok(nested_head) if nested_head == head => {}
            Ok(nested_head) => report.error(
                "mount_head",
                format!(
                    "mount {path}: sideline HEAD {nested_head} does not match mount head {head}"
                ),
            ),
            Err(error) => report.error(
                "mount_open",
                format!("mount {path}: cannot read sideline HEAD: {error}"),
            ),
        }

        let Some(entry) = registry.sidelines.values().find(|entry| entry.path == path) else {
            report.error(
                "mount_registry",
                format!(
                    "mount {path}: not registered in {}",
                    sideline::SIDELINES_FILE
                ),
            );
            continue;
        };
        let pack_root = sideline::pack_dir(metro_dir, &entry.id);
        if !pack_root.join("objects").is_dir() {
            report.error(
                "mount_pack",
                format!(
                    "mount {path}: central backup {} is missing; run `metro line sideline pack {path}`",
                    pack_root.display()
                ),
            );
            continue;
        }
        let pack = ObjectStore::new(&pack_root, max_object_size);
        let mut roots = Roots::default();
        roots.push(head, RootKind::Mount, format!("mount {path} head"));
        let analysis = reachability::walk(&pack, &roots, max_path_bytes);
        for issue in &analysis.errors {
            report.error(
                "mount_pack",
                format!("mount {path}: central backup: {}", issue.message),
            );
        }
        let missing: Vec<ObjectId> = analysis
            .reachable
            .iter()
            .copied()
            .filter(|id| !pack.exists(*id))
            .collect();
        if !missing.is_empty() {
            const LISTED: usize = 10;
            let listed: Vec<String> = missing
                .iter()
                .take(LISTED)
                .map(|id| id.to_string())
                .collect();
            let more = if missing.len() > LISTED {
                format!(" (+{} more)", missing.len() - LISTED)
            } else {
                String::new()
            };
            report.error(
                "mount_pack",
                format!(
                    "mount {path}: central backup is missing {} object(s): {}{more}",
                    missing.len(),
                    listed.join(", ")
                ),
            );
        }
    }
    Ok(())
}

/// Check a single line (the current line of a repository handle).
pub fn run(
    store: &ObjectStore,
    metro_dir: &Path,
    worktree_root: &Path,
    line_id: LineId,
    max_path_bytes: usize,
    max_object_size: u32,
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

    if analysis.stats.mounts > 0 {
        let heads: Vec<ObjectId> = match snapshot.head {
            Some(head) if !head.is_zero() => vec![head],
            _ => Vec::new(),
        };
        add_mount_checks(
            &mut report,
            worktree_root,
            metro_dir,
            max_object_size,
            max_path_bytes,
            &heads,
            &cache,
        )?;
    }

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
    worktree_root: &Path,
    inputs: &reachability::RootInputs<'_>,
    max_path_bytes: usize,
    max_object_size: u32,
) -> Result<FsckReport, CoreError> {
    let mut merged = FsckReport::default();
    let (ids, cache) = verify_objects(store, &mut merged)?;
    let mut warnings = BTreeSet::new();
    let mut roots = Roots::default();
    let mut refs_readable = true;
    let mut line_heads = BTreeSet::new();

    for (id, name) in inputs.lines {
        let snapshot = reachability::snapshot_line_cached(&cache, metro_dir, *id, name);
        for warning in line_warnings(&snapshot, name) {
            warnings.insert(warning);
        }
        roots.errors.extend(snapshot.roots.errors);
        roots.entries.extend(snapshot.roots.entries);
        refs_readable &= snapshot.head.is_some();
        if let Some(head) = snapshot.head {
            if !head.is_zero() {
                line_heads.insert(head);
            }
        }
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

    if analysis.stats.mounts > 0 {
        let heads: Vec<ObjectId> = line_heads.into_iter().collect();
        add_mount_checks(
            &mut merged,
            worktree_root,
            metro_dir,
            max_object_size,
            max_path_bytes,
            &heads,
            &cache,
        )?;
    }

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

    fn sideline_repo(dir: &TestDir) -> Repository {
        let mut repo = repo(dir);
        fs::create_dir_all(dir.0.join("sub")).unwrap();
        fs::write(dir.0.join("sub/a.txt"), b"one\n").unwrap();
        repo.stage_file("sub/a.txt").unwrap();
        repo.commit("first").unwrap();
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        repo.pack_sideline("sub").unwrap();
        repo
    }

    #[test]
    fn mount_head_mismatch_is_an_error() {
        let dir = TestDir::new();
        let repo = sideline_repo(&dir);

        // A sideline commit that was not merged moves the nested HEAD past the
        // mount entry recorded in the parent tree.
        let nested =
            Repository::open_named(dir.0.join("sub"), crate::sideline::SIDELINE_DIR).unwrap();
        fs::write(dir.0.join("sub/b.txt"), b"two\n").unwrap();
        nested.stage_file("b.txt").unwrap();
        nested.commit("second").unwrap();

        let report = repo.fsck().unwrap();
        assert!(!report.ok(), "fsck accepted a stale mount head");
        assert!(
            report.errors.iter().any(|issue| issue.code == "mount_head"),
            "errors: {:?}",
            report.errors
        );
    }

    #[test]
    fn missing_sideline_pack_object_is_an_error() {
        let dir = TestDir::new();
        let repo = sideline_repo(&dir);

        let nested =
            Repository::open_named(dir.0.join("sub"), crate::sideline::SIDELINE_DIR).unwrap();
        let head = nested.head_commit().unwrap().unwrap();
        let (entries, _) =
            crate::tree::flatten_tree_with_mounts(nested.store(), head.tree()).unwrap();
        let blob = entries[0].blob_id;
        let mut sidelines = repo.list_sidelines().unwrap();
        let entry = sidelines.remove(0);
        let hex = blob.to_hex();
        let path = crate::sideline::pack_dir(repo.metro_dir(), &entry.id)
            .join("objects")
            .join(&hex[..2])
            .join(&hex[2..]);
        assert!(path.is_file(), "pack object missing before the test");
        fs::remove_file(path).unwrap();

        let report = repo.fsck().unwrap();
        assert!(!report.ok(), "fsck accepted an incomplete central pack");
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code == "mount_pack" && issue.message.contains(&hex)),
            "errors: {:?}",
            report.errors
        );
    }
}
