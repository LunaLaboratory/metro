//! Shared reachability for `fsck` and `gc` (D19, BUG-0012).
//!
//! The rule "which objects must be kept" lives here and nowhere else:
//!
//! ```text
//! collect_roots()  → line refs / indexes / index.next / tags / tombstones
//! walk()           → commit, tree, blob, chunk list
//! Reachability     → reachable set + errors (fail-closed)
//! ```
//!
//! `fsck`, `gc --dry-run` and `gc` all consume this module, so a root added
//! here is protected by every caller at once. Mount entries are deliberately
//! not followed: they point into a sideline's own object store, which central
//! GC neither owns nor may delete (see `docs/GC.md` §3.3, §4).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;

use metro_domain::{LineId, Object, ObjectId, ObjectType, TreeEntryKind, MAX_TREE_DEPTH};
use metro_storage::ObjectStore;

use crate::index::Index;
use crate::refs::RefStore;

/// One-read verification cache filled by `fsck`.
///
/// `types` covers every verified object; `objects` holds decoded
/// commit/tree/chunk-list content (blobs are not materialised) and
/// `blob_lens` lets chunked files verify chunk lengths without a second read.
#[derive(Clone, Debug, Default)]
pub struct VerifiedObjects {
    pub types: HashMap<ObjectId, ObjectType>,
    pub objects: HashMap<ObjectId, Object>,
    pub blob_lens: HashMap<ObjectId, u32>,
}

impl VerifiedObjects {
    pub fn insert(
        &mut self,
        id: ObjectId,
        object_type: ObjectType,
        object: Option<Object>,
        payload_len: u32,
    ) {
        self.types.insert(id, object_type);
        if object_type == ObjectType::Blob {
            self.blob_lens.insert(id, payload_len);
        }
        if let Some(object) = object {
            self.objects.insert(id, object);
        }
    }
}

/// Where reachability reads object types/content from.
trait ObjectSource {
    fn object_type(&self, id: ObjectId) -> Result<ObjectType, String>;
    fn read(&self, id: ObjectId) -> Result<Object, String>;
    fn blob_len(&self, id: ObjectId) -> Result<u32, String>;
}

impl ObjectSource for ObjectStore {
    fn object_type(&self, id: ObjectId) -> Result<ObjectType, String> {
        ObjectStore::object_type(self, id).map_err(|error| error.to_string())
    }

    fn read(&self, id: ObjectId) -> Result<Object, String> {
        ObjectStore::read(self, id).map_err(|error| error.to_string())
    }

    fn blob_len(&self, id: ObjectId) -> Result<u32, String> {
        match ObjectStore::read(self, id).map_err(|error| error.to_string())? {
            Object::Blob(blob) => {
                u32::try_from(blob.bytes().len()).map_err(|_| "blob is too large".to_owned())
            }
            other => Err(format!("expected blob, got {:?}", other.object_type())),
        }
    }
}

impl ObjectSource for VerifiedObjects {
    fn object_type(&self, id: ObjectId) -> Result<ObjectType, String> {
        self.types
            .get(&id)
            .copied()
            .ok_or_else(|| "object was not verified".to_owned())
    }

    fn read(&self, id: ObjectId) -> Result<Object, String> {
        self.objects
            .get(&id)
            .cloned()
            .ok_or_else(|| "object content is not cached".to_owned())
    }

    fn blob_len(&self, id: ObjectId) -> Result<u32, String> {
        self.blob_lens
            .get(&id)
            .copied()
            .ok_or_else(|| "blob length is not cached".to_owned())
    }
}

/// Why an object is a root. Kept small; used for diagnostics and test asserts.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RootKind {
    LineRef,
    Index,
    IndexNext,
    Tag,
    Tombstone,
    Pin,
    /// A running addon session's pinned commit (M-1).
    Session,
    /// A sideline Mount head: a commit in the sideline's own store.
    Mount,
}

/// A root object and where it came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Root {
    pub id: ObjectId,
    pub kind: RootKind,
    pub source: String,
}

/// A failure while deciding what to keep. Any error makes `gc` fail closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReachabilityError {
    pub code: &'static str,
    pub message: String,
}

/// Collected roots plus the problems found while reading their sources.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roots {
    pub entries: Vec<Root>,
    pub errors: Vec<ReachabilityError>,
}

impl Roots {
    pub fn push(&mut self, id: ObjectId, kind: RootKind, source: impl Into<String>) {
        if id.is_zero() {
            return;
        }
        self.entries.push(Root {
            id,
            kind,
            source: source.into(),
        });
    }

    pub fn error(&mut self, code: &'static str, message: impl Into<String>) {
        self.errors.push(ReachabilityError {
            code,
            message: message.into(),
        });
    }
}

/// Result of a reachability analysis: deterministic and independent of the
/// caller.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Reachability {
    pub roots: Vec<Root>,
    pub reachable: BTreeSet<ObjectId>,
    pub errors: Vec<ReachabilityError>,
    pub stats: ReachabilityStats,
}

/// Work performed while collecting the reachable set. `header_reads` counts
/// `ObjectStore::object_type` calls (the fsck cost that G7 added).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReachabilityStats {
    pub root_count: usize,
    pub commits: usize,
    pub trees: usize,
    pub chunk_lists: usize,
    pub blobs: usize,
    pub header_reads: usize,
    /// Mount entries seen while walking reachable trees. Used by `fsck` to
    /// decide whether mount verification is needed at all (0 = no extra work).
    pub mounts: usize,
}

impl Reachability {
    pub fn ok(&self) -> bool {
        self.errors.is_empty()
    }
}

/// Everything needed to describe one line's keep-set.
#[derive(Clone, Debug, Default)]
pub struct LineSnapshot {
    pub roots: Roots,
    /// `None` when the ref file is missing or unreadable (already an error).
    pub head: Option<ObjectId>,
    pub head_generation: Option<u64>,
    pub index_head: Option<ObjectId>,
    pub index_generation: Option<u64>,
    pub index_missing: bool,
    pub index_next_pending: bool,
}

/// Roots collected from outside the per-line snapshot: tags, tombstones, pins
/// and active addon sessions.
#[derive(Clone, Copy, Debug)]
pub struct RootInputs<'a> {
    pub lines: &'a [(LineId, String)],
    pub tags: &'a [(String, ObjectId)],
    pub tombstones: &'a [(String, ObjectId)],
    pub pins: &'a [(String, ObjectId)],
    pub sessions: &'a [(String, ObjectId)],
}

/// Type lookup for root validation: direct store reads or the fsck cache.
enum TypeLookup<'a> {
    Store(&'a ObjectStore),
    Cache(&'a VerifiedObjects),
}

impl TypeLookup<'_> {
    fn object_type(&self, id: ObjectId) -> Result<ObjectType, String> {
        match self {
            Self::Store(store) => ObjectSource::object_type(*store, id),
            Self::Cache(cache) => cache.object_type(id),
        }
    }
}

/// Read one line's ref, index and `index.next`, and turn them into roots.
///
/// Errors are recorded, not returned: `gc` must refuse to delete anything when
/// a root cannot be read, while `fsck` reports the same problems.
pub fn snapshot_line(
    store: &ObjectStore,
    metro_dir: &Path,
    line_id: LineId,
    label: &str,
) -> LineSnapshot {
    snapshot_line_with(&TypeLookup::Store(store), metro_dir, line_id, label)
}

/// `fsck` variant: validate index entry types from the verification cache.
pub fn snapshot_line_cached(
    cache: &VerifiedObjects,
    metro_dir: &Path,
    line_id: LineId,
    label: &str,
) -> LineSnapshot {
    snapshot_line_with(&TypeLookup::Cache(cache), metro_dir, line_id, label)
}

fn snapshot_line_with(
    lookup: &TypeLookup<'_>,
    metro_dir: &Path,
    line_id: LineId,
    label: &str,
) -> LineSnapshot {
    let mut snapshot = LineSnapshot::default();

    let reference = match RefStore::new(metro_dir, line_id).read() {
        Ok(Some(reference)) => Some(reference),
        Ok(None) => {
            snapshot
                .roots
                .error("ref", format!("{label}: ref file is missing"));
            None
        }
        Err(error) => {
            snapshot.roots.error("ref", format!("{label}: {error}"));
            None
        }
    };
    if let Some(reference) = &reference {
        snapshot.head = Some(reference.head);
        snapshot.head_generation = Some(reference.generation);
        snapshot
            .roots
            .push(reference.head, RootKind::LineRef, format!("{label} head"));
    }

    let index_path = metro_dir.join("lines").join(line_id.to_hex()).join("index");
    snapshot.index_missing = !index_path.is_file();
    let index = match Index::read(&index_path, line_id) {
        Ok(index) => index,
        Err(error) => {
            snapshot.roots.error("index", format!("{label}: {error}"));
            Index::empty(line_id)
        }
    };
    if !snapshot.index_missing {
        snapshot.index_head = Some(index.head);
        snapshot.index_generation = Some(index.index_generation);
    }
    add_index_roots(
        lookup,
        &index,
        RootKind::Index,
        &format!("{label} index"),
        &mut snapshot.roots,
    );

    let index_next_path = metro_dir
        .join("lines")
        .join(line_id.to_hex())
        .join("index.next");
    if index_next_path.is_file() {
        match Index::read(&index_next_path, line_id) {
            Ok(next) => {
                snapshot.index_next_pending = true;
                add_index_roots(
                    lookup,
                    &next,
                    RootKind::IndexNext,
                    &format!("{label} index.next"),
                    &mut snapshot.roots,
                );
            }
            Err(error) => {
                // A pending index that cannot be parsed may still be the only
                // reference to staged objects: never guess, refuse to delete.
                snapshot.roots.error(
                    "index_next",
                    format!("{label}: index.next is unreadable: {error}"),
                );
            }
        }
    }

    snapshot
}

/// Validate index entries and add them as roots.
///
/// An index entry must point at a blob or a chunk list. Anything else is a
/// corrupt index that must not be trusted as a keep-set.
fn add_index_roots(
    lookup: &TypeLookup<'_>,
    index: &Index,
    kind: RootKind,
    source: &str,
    roots: &mut Roots,
) {
    for entry in index.entries() {
        match lookup.object_type(entry.blob_id) {
            Ok(ObjectType::Blob) | Ok(ObjectType::ChunkList) => {
                roots.push(entry.blob_id, kind, format!("{source}: {}", entry.path));
            }
            Ok(other) => roots.error(
                "index_entry_type",
                format!(
                    "{source}: entry {} points to {other:?}, expected blob or chunk list",
                    entry.path
                ),
            ),
            Err(error) => roots.error(
                "index_missing_blob",
                format!(
                    "{source}: entry {} points to missing {}: {error}",
                    entry.path, entry.blob_id
                ),
            ),
        }
    }
}

/// Tags and tombstones are roots regardless of their object type. `fsck`
/// additionally enforces that they point at commits; `gc` must stay
/// conservative even when that check fails.
pub fn meta_roots(inputs: &RootInputs<'_>) -> Roots {
    let mut roots = Roots::default();
    for (name, head) in inputs.tags {
        roots.push(*head, RootKind::Tag, format!("tag {name}"));
    }
    for (name, head) in inputs.tombstones {
        roots.push(*head, RootKind::Tombstone, format!("tombstone {name}"));
    }
    for (name, id) in inputs.pins {
        roots.push(*id, RootKind::Pin, format!("pin {name}"));
    }
    for (name, head) in inputs.sessions {
        roots.push(*head, RootKind::Session, format!("session {name}"));
    }
    roots
}

/// Collect every root for a whole repository and walk it once.
pub fn analyze(
    store: &ObjectStore,
    metro_dir: &Path,
    inputs: &RootInputs<'_>,
    max_path_bytes: usize,
) -> Reachability {
    let mut roots = Roots::default();
    for (id, name) in inputs.lines {
        let snapshot = snapshot_line(store, metro_dir, *id, name);
        roots.entries.extend(snapshot.roots.entries);
        roots.errors.extend(snapshot.roots.errors);
    }
    let meta = meta_roots(inputs);
    roots.entries.extend(meta.entries);
    roots.errors.extend(meta.errors);
    walk(store, &roots, max_path_bytes)
}

/// Walk every root and return the reachable set.
///
/// Deterministic: roots are visited in the order given, the reachable set is a
/// `BTreeSet`, and errors are appended in traversal order. Duplicate and cyclic
/// references are handled by `visited`.
pub fn walk(store: &ObjectStore, roots: &Roots, max_path_bytes: usize) -> Reachability {
    walk_source(store, roots, max_path_bytes)
}

/// `fsck` variant: walk using the one-read verification cache.
pub fn walk_cached(cache: &VerifiedObjects, roots: &Roots, max_path_bytes: usize) -> Reachability {
    walk_source(cache, roots, max_path_bytes)
}

fn walk_source<S: ObjectSource>(source: &S, roots: &Roots, max_path_bytes: usize) -> Reachability {
    let mut state = WalkState {
        max_path_bytes,
        visited: HashSet::new(),
        reachable: BTreeSet::new(),
        errors: Vec::new(),
        stats: ReachabilityStats {
            root_count: roots.entries.len(),
            ..Default::default()
        },
    };
    for root in &roots.entries {
        state.walk_root(source, root);
    }
    let mut errors = roots.errors.clone();
    errors.extend(state.errors);
    Reachability {
        roots: roots.entries.clone(),
        reachable: state.reachable,
        errors,
        stats: state.stats,
    }
}

struct WalkState {
    max_path_bytes: usize,
    visited: HashSet<ObjectId>,
    reachable: BTreeSet<ObjectId>,
    errors: Vec<ReachabilityError>,
    stats: ReachabilityStats,
}

impl WalkState {
    fn error(&mut self, code: &'static str, message: impl Into<String>) {
        self.errors.push(ReachabilityError {
            code,
            message: message.into(),
        });
    }

    fn walk_root<S: ObjectSource>(&mut self, source: &S, root: &Root) {
        self.stats.header_reads += 1;
        let object_type = match source.object_type(root.id) {
            Ok(object_type) => object_type,
            Err(error) => {
                // The root is still referenced even when its header is corrupt.
                // Never let it look unreachable to gc / prune.
                self.reachable.insert(root.id);
                self.error("object", format!("{}: {error}", root.source));
                return;
            }
        };
        // A ref must point at a commit. Index roots carry blobs / chunk lists,
        // and tag / tombstone heads are validated by `fsck` separately; those
        // are followed by their actual type so that a corrupt ref can never
        // make a reachable object look deletable.
        if matches!(root.kind, RootKind::LineRef | RootKind::Mount)
            && object_type != ObjectType::Commit
        {
            self.reachable.insert(root.id);
            self.error(
                "ref_not_commit",
                format!("{} is {object_type:?}, expected commit", root.id),
            );
            return;
        }
        match object_type {
            ObjectType::Commit => self.walk_commit(source, root.id),
            ObjectType::Tree => self.walk_tree(source, root.id, "", 0),
            ObjectType::Blob => {
                if self.reachable.insert(root.id) {
                    self.stats.blobs += 1;
                }
            }
            ObjectType::ChunkList => self.walk_chunklist_root(source, root.id),
        }
    }

    /// Commit history can be long (the VM power-loss run reached ~11k commits),
    /// so parents are walked with an explicit stack, never recursion.
    fn walk_commit<S: ObjectSource>(&mut self, source: &S, root: ObjectId) {
        let mut pending = vec![root];
        while let Some(id) = pending.pop() {
            if !self.visited.insert(id) {
                continue;
            }
            match source.read(id) {
                Ok(Object::Commit(commit)) => {
                    self.stats.commits += 1;
                    self.reachable.insert(id);
                    self.walk_tree(source, commit.tree(), "", 0);
                    for parent in commit.parents() {
                        if !self.visited.contains(parent) {
                            pending.push(*parent);
                        }
                    }
                }
                Ok(other) => {
                    self.reachable.insert(id);
                    self.error(
                        "ref_not_commit",
                        format!("{id} is {:?}, expected commit", other.object_type()),
                    )
                }
                Err(error) => {
                    self.reachable.insert(id);
                    self.error("object", format!("{id}: {error}"))
                }
            }
        }
    }

    fn walk_tree<S: ObjectSource>(&mut self, source: &S, id: ObjectId, prefix: &str, depth: usize) {
        if depth > MAX_TREE_DEPTH {
            self.error("tree_depth", format!("tree depth exceeds {MAX_TREE_DEPTH}"));
            return;
        }
        if !self.visited.insert(id) {
            return;
        }
        match source.read(id) {
            Ok(Object::Tree(tree)) => {
                self.stats.trees += 1;
                self.reachable.insert(id);
                for entry in tree.entries() {
                    let path = if prefix.is_empty() {
                        entry.name.clone()
                    } else {
                        format!("{prefix}/{}", entry.name)
                    };
                    if path.len() > self.max_path_bytes {
                        self.error("path_too_long", format!("{path}: {} bytes", path.len()));
                        continue;
                    }
                    match entry.kind {
                        TreeEntryKind::Tree => self.walk_tree(source, entry.id, &path, depth + 1),
                        TreeEntryKind::Blob => {
                            self.stats.header_reads += 1;
                            match source.object_type(entry.id) {
                                // The header is enough; every object's content hash
                                // is verified separately by `fsck`.
                                Ok(ObjectType::Blob) => {
                                    if self.reachable.insert(entry.id) {
                                        self.stats.blobs += 1;
                                    }
                                }
                                Ok(other) => self.error(
                                    "tree_entry_type",
                                    format!("{path}: expected blob, got {other:?}"),
                                ),
                                Err(error) => {
                                    self.reachable.insert(entry.id);
                                    self.error("object", format!("{path}: {error}"))
                                }
                            }
                        }
                        TreeEntryKind::ChunkList => match source.read(entry.id) {
                            Ok(Object::ChunkList(list)) => {
                                if self.reachable.insert(entry.id) {
                                    self.stats.chunk_lists += 1;
                                }
                                self.walk_chunks(source, &list, &path);
                            }
                            Ok(other) => {
                                self.reachable.insert(entry.id);
                                self.error(
                                    "tree_entry_type",
                                    format!(
                                        "{path}: expected chunk list, got {:?}",
                                        other.object_type()
                                    ),
                                )
                            }
                            Err(error) => {
                                self.reachable.insert(entry.id);
                                self.error("object", format!("{path}: {error}"))
                            }
                        },
                        TreeEntryKind::Mount => {
                            // A Mount points into a sideline's own object store.
                            // It is not a central object: do not read it, do not
                            // mark it reachable, and never delete through it
                            // (docs/GC.md §3.3). Counting it lets `fsck` skip
                            // mount verification entirely when there are none.
                            self.stats.mounts += 1;
                        }
                    }
                }
            }
            Ok(other) => {
                self.reachable.insert(id);
                self.error(
                    "expected_tree",
                    format!("{id} is {:?}, expected tree", other.object_type()),
                )
            }
            Err(error) => {
                self.reachable.insert(id);
                self.error("object", format!("{id}: {error}"))
            }
        }
    }

    fn walk_chunklist_root<S: ObjectSource>(&mut self, source: &S, id: ObjectId) {
        match source.read(id) {
            Ok(Object::ChunkList(list)) => {
                if self.reachable.insert(id) {
                    self.stats.chunk_lists += 1;
                }
                self.walk_chunks(source, &list, "");
            }
            Ok(other) => {
                self.reachable.insert(id);
                self.error(
                    "root_type",
                    format!("{id} is {:?}, expected chunk list", other.object_type()),
                )
            }
            Err(error) => {
                self.reachable.insert(id);
                self.error("object", format!("{id}: {error}"))
            }
        }
    }

    fn walk_chunks<S: ObjectSource>(
        &mut self,
        source: &S,
        list: &metro_domain::ChunkList,
        path: &str,
    ) {
        for chunk in list.chunks() {
            match source.blob_len(chunk.id) {
                Ok(len) => {
                    if u64::from(len) != chunk.len {
                        self.error(
                            "chunk_length",
                            format!("{path}: chunk {} has an unexpected length", chunk.id),
                        );
                    } else if self.reachable.insert(chunk.id) {
                        self.stats.blobs += 1;
                    }
                }
                Err(error) => {
                    self.reachable.insert(chunk.id);
                    self.error("chunk_type", format!("{path}: chunk {}: {error}", chunk.id))
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::repository::Repository;
    use metro_domain::{Blob, Commit, FileMode, Identity, Object, Tree, TreeEntry, TreeEntryKind};
    use metro_test_support::StoreWriteExt;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-reachability-test-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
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

    fn init(dir: &TestDir) -> Repository {
        Repository::init(dir.path(), "Test", "test@example.com").unwrap()
    }

    fn write_file(dir: &TestDir, name: &str, text: &str) {
        fs::write(dir.path().join(name), text.as_bytes()).unwrap();
    }

    fn commit_file(repo: &Repository, dir: &TestDir, name: &str) -> ObjectId {
        write_file(dir, name, "one\n");
        repo.stage_file(name).unwrap();
        repo.commit(name).unwrap()
    }

    fn analyze_repo(repo: &Repository) -> Reachability {
        let (lines, tags, tombstones, pins, sessions) = repo.reachability_inputs().unwrap();
        let inputs = RootInputs {
            lines: &lines,
            tags: &tags,
            tombstones: &tombstones,
            pins: &pins,
            sessions: &sessions,
        };
        analyze(
            repo.store(),
            repo.metro_dir(),
            &inputs,
            repo.config().max_path_bytes,
        )
    }

    fn identity() -> Identity {
        Identity::new("Test", "test@example.com", 1, 0)
    }

    #[test]
    fn staged_blob_is_a_root_for_fsck_and_gc() {
        let dir = TestDir::new();
        let repo = init(&dir);
        commit_file(&repo, &dir, "a.txt");
        write_file(&dir, "staged.txt", "staged\n");
        repo.stage_file("staged.txt").unwrap();
        let staged = repo
            .read_index()
            .unwrap()
            .entries()
            .iter()
            .find(|entry| entry.path == "staged.txt")
            .unwrap()
            .blob_id;

        let analysis = analyze_repo(&repo);
        assert!(analysis.ok(), "errors: {:?}", analysis.errors);
        assert!(
            analysis.reachable.contains(&staged),
            "staged blob is not a root"
        );

        let fsck = repo.fsck_all_lines().unwrap();
        assert!(fsck.ok(), "errors: {:?}", fsck.errors);
        assert!(!fsck.unreachable.contains(&staged));
        let gc = repo.gc(true).unwrap();
        assert_eq!(
            fsck.unreachable, gc.unreachable,
            "fsck and gc disagree about unreachable objects"
        );
    }

    #[test]
    fn index_next_blob_is_a_root() {
        let dir = TestDir::new();
        let repo = init(&dir);
        commit_file(&repo, &dir, "a.txt");
        let committed_index = fs::read(repo.index_path()).unwrap();

        write_file(&dir, "staged.txt", "staged\n");
        repo.stage_file("staged.txt").unwrap();
        let staged = repo
            .read_index()
            .unwrap()
            .entries()
            .iter()
            .find(|entry| entry.path == "staged.txt")
            .unwrap()
            .blob_id;
        fs::copy(repo.index_path(), repo.index_next_path()).unwrap();
        fs::write(repo.index_path(), &committed_index).unwrap();

        let analysis = analyze_repo(&repo);
        assert!(analysis.ok(), "errors: {:?}", analysis.errors);
        assert!(
            analysis.reachable.contains(&staged),
            "index.next blob is not a root"
        );

        let fsck = repo.fsck_all_lines().unwrap();
        assert!(fsck.ok(), "errors: {:?}", fsck.errors);
        assert!(!fsck.unreachable.contains(&staged));
        assert!(fsck.warnings.iter().any(|w| w.contains("index.next")));

        repo.gc(false).unwrap();
        assert!(
            repo.store().exists(staged),
            "gc removed an object referenced by index.next"
        );
    }

    #[test]
    fn corrupt_index_next_fails_closed() {
        let dir = TestDir::new();
        let repo = init(&dir);
        commit_file(&repo, &dir, "a.txt");
        fs::write(repo.index_next_path(), b"not an index file").unwrap();

        let fsck = repo.fsck_all_lines().unwrap();
        assert!(
            fsck.errors.iter().any(|issue| issue.code == "index_next"),
            "errors: {:?}",
            fsck.errors
        );
        let error = repo.gc(false).unwrap_err();
        assert!(
            format!("{error}").contains("fsck"),
            "gc should refuse: {error}"
        );
    }

    #[test]
    fn missing_referenced_object_fails_closed() {
        let dir = TestDir::new();
        let repo = init(&dir);
        commit_file(&repo, &dir, "a.txt");
        let blob = repo.read_index().unwrap().entries()[0].blob_id;
        fs::remove_file(repo.store().object_path(blob)).unwrap();

        assert!(repo.gc(false).is_err());
        let fsck = repo.fsck_all_lines().unwrap();
        assert!(!fsck.ok());
    }

    #[test]
    fn duplicate_references_are_walked_once_and_deterministic() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let head = commit_file(&repo, &dir, "a.txt");
        let tree = repo.head_commit().unwrap().unwrap().tree();
        let duplicated = Commit::new(
            vec![head, head],
            tree,
            identity(),
            identity(),
            "duplicate parents",
            repo.line_id(),
        )
        .unwrap();
        let duplicated_id = repo.store().write(&Object::Commit(duplicated)).unwrap();
        let reference = repo.ref_state().unwrap();
        repo.refs()
            .write(
                Some(reference),
                crate::refs::Ref {
                    head: duplicated_id,
                    generation: reference.generation + 1,
                },
            )
            .unwrap();

        let first = analyze_repo(&repo);
        let second = analyze_repo(&repo);
        assert!(first.ok(), "errors: {:?}", first.errors);
        assert_eq!(first, second, "analysis is not deterministic");
        assert!(first.reachable.contains(&head));
        assert!(first.reachable.contains(&duplicated_id));
    }

    #[test]
    fn mount_entries_are_not_followed() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let blob = repo
            .store()
            .write(&Object::Blob(Blob::new(b"hello\n".to_vec())))
            .unwrap();
        let mount_head = ObjectId::from_bytes([7u8; 32]);
        let tree = Tree::new(vec![
            TreeEntry::new("a.txt", FileMode::Regular, TreeEntryKind::Blob, blob).unwrap(),
            TreeEntry::new("mnt", FileMode::Directory, TreeEntryKind::Mount, mount_head).unwrap(),
        ])
        .unwrap();
        let tree_id = repo.store().write(&Object::Tree(tree)).unwrap();
        let commit = Commit::new(
            vec![],
            tree_id,
            identity(),
            identity(),
            "mount",
            repo.line_id(),
        )
        .unwrap();
        let commit_id = repo.store().write(&Object::Commit(commit)).unwrap();
        let unborn = repo.ref_state().unwrap();
        repo.refs()
            .write(
                Some(unborn),
                crate::refs::Ref {
                    head: commit_id,
                    generation: 1,
                },
            )
            .unwrap();

        let analysis = analyze_repo(&repo);
        assert!(analysis.ok(), "errors: {:?}", analysis.errors);
        assert!(analysis.reachable.contains(&blob));
        assert!(
            !analysis.reachable.contains(&mount_head),
            "a Mount head must not enter the central keep-set"
        );
        // Without an actual sideline checkout or backup, fsck now reports the
        // mount as broken (v1.2 package G) instead of accepting it.
        let report = repo.fsck_all_lines().unwrap();
        assert!(
            report
                .errors
                .iter()
                .any(|issue| issue.code.starts_with("mount_")),
            "errors: {:?}",
            report.errors
        );
    }
}
