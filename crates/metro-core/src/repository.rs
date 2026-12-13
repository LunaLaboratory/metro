use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use metro_domain::{
    Blob, BlobId, ChunkList, ChunkListId, Commit, CommitId, CommitSignature, FileMode, Identity,
    LineId, Object, ObjectId, ObjectType, TreeEntryKind, TreeId,
};
use metro_format::object_id;
#[cfg(feature = "fault")]
use metro_storage::fault::{self, FaultPoint};
use metro_storage::profile;
use metro_storage::{Durability, ObjectStore, StorageError};
use metro_vrw::{atomic_replace_with, atomic_write, WriterLock};
use metro_vrw::{Actor, Policy as VrwPolicy, RepoPath, Scope, Vrw};

use crate::branchline::{
    self, BranchlineConfig, BranchlineEntry, BranchlineSidelineEntry, BranchlineSidelines,
    Branchlines,
};
use crate::config::RepoConfig;
use crate::error::CoreError;
use crate::index::{validate_index_path, Index, IndexEntry};
use crate::line::{self, LineMeta, LineStore};
use crate::merge::merge_value;
use crate::recovery::{self, IndexRecovery, IndexState, RefState};
use crate::refs::{Ref, RefStore};
use crate::sideline::{self, PackMeta, SidelineEntry, Sidelines};
use crate::tree::{
    flatten_tree, flatten_tree_with_mounts, write_tree_from_index, write_tree_with_limits,
    MountEntry, ObjectWriter,
};
use crate::worktree;

static LINE_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChangeKind {
    Added,
    Modified,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatusEntry {
    pub path: String,
    pub kind: ChangeKind,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Status {
    pub head: ObjectId,
    pub staged: Vec<StatusEntry>,
    pub unstaged: Vec<StatusEntry>,
    pub untracked: Vec<String>,
    pub mounts: Vec<MountEntry>,
    /// The index is based on another head (M-17 / M-19).
    pub base_mismatch: bool,
    /// Head recorded by the index (meaningful when `base_mismatch`).
    pub base_head: ObjectId,
}

/// Result of staging paths with `add`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AddReport {
    pub staged: usize,
    /// Symlinks skipped during directory expansion (they are not supported).
    pub skipped_symlinks: Vec<String>,
}

/// Result of `fsck --prune-corrupt` (unsafe power-loss cleanup).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CorruptPruneReport {
    pub dry_run: bool,
    pub scanned_loose: usize,
    pub unreachable_loose: usize,
    /// Unreachable loose objects that failed decode/hash.
    pub corrupt_unreachable: usize,
    pub removed: usize,
    /// Unreachable loose objects that are still valid (kept).
    pub kept_valid: usize,
    /// Unreachable objects whose read failed with an I/O error (kept).
    pub skipped_unreadable: usize,
    /// Corrupt objects inside packs (cannot be removed individually).
    pub packed_corrupt: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GcReport {
    pub scanned: usize,
    pub reachable: usize,
    pub reachable_loose: usize,
    pub reachable_packed: usize,
    /// Union of loose and packed unreachable ids (compatibility field).
    pub unreachable: Vec<ObjectId>,
    pub loose_unreachable: usize,
    pub packed_unreachable: usize,
    /// Loose objects removed (compatibility field for `removed_loose`).
    pub removed: usize,
    pub removed_loose: usize,
    pub removed_packed: usize,
    pub repacked_objects: usize,
    pub packs_before: usize,
    pub retired_packs: usize,
    pub dry_run: bool,
    /// True when this run was allowed to delete (the v1.1 `--prune-now`).
    pub pruned: bool,
    /// Grace window applied to candidate deletions (days; 0 = no grace).
    pub grace_days: u64,
    /// True when object age was ignored.
    pub force: bool,
    /// Unreachable loose objects kept because they are younger than the grace
    /// window.
    pub kept_loose: usize,
    /// Unreachable packed objects kept because their pack file is younger than
    /// the grace window (coarse: the newest pack file decides).
    pub kept_packed: usize,
}

/// Options for [`Repository::gc_with_options`] (v1.1 GC grace).
///
/// The plain [`Repository::gc`] keeps its pre-v1.1 contract (delete everything
/// when `dry_run` is false); the CLI uses these options instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GcOptions {
    /// Delete unreachable objects. `false` is a report-only run.
    pub prune: bool,
    /// Objects younger than this many days are kept even when pruning.
    pub grace_days: u64,
    /// Clock used for the grace cutoff (ns since the Unix epoch).
    pub now_ns: i64,
    /// Ignore object age and delete every unreachable object.
    pub force: bool,
}

impl Default for GcOptions {
    fn default() -> Self {
        Self {
            prune: false,
            grace_days: 14,
            now_ns: now_ns(),
            force: false,
        }
    }
}

/// Result of `gc --sidelines` for one registered sideline.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidelineGcEntry {
    pub id: String,
    pub path: String,
    /// Objects reachable from the sideline's own roots.
    pub reachable: usize,
    /// Everything the sweep would delete (sorted by `list_object_ids`).
    pub unreachable: Vec<ObjectId>,
    pub loose_unreachable: usize,
    pub packed_unreachable: usize,
    /// Objects actually removed (`removed_loose + removed_packed`).
    pub removed: usize,
    pub removed_loose: usize,
    pub removed_packed: usize,
}

/// `gc --sidelines`: unreachable objects in every sideline store.
///
/// Sideline stores are caches of their own history, so this sweep has no grace
/// window (unlike the parent `gc`). The parent repository, its objects and the
/// central backup packs are never modified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SidelineGcReport {
    pub sidelines: Vec<SidelineGcEntry>,
    pub removed: usize,
    pub dry_run: bool,
}

/// One fork sideline found in a branchline checkout or its central pack.
#[derive(Clone, Debug)]
struct ForkSideline {
    /// Composite `[BranchlineID]-[SidelineID]`.
    id: String,
    /// Path relative to the branchline checkout.
    path: String,
    local_head: Option<ObjectId>,
    packed_head: Option<ObjectId>,
}

/// Lines, tags and tombstones: the inputs shared by `fsck --all-lines` and
/// `gc` (D19 / BUG-0012).
type ReachabilityInputs = (
    Vec<(LineId, String)>,
    Vec<(String, ObjectId)>,
    Vec<(String, ObjectId)>,
    Vec<(String, ObjectId)>,
    Vec<(String, ObjectId)>,
);

/// How a merge finished (D11).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    UpToDate,
    FastForward,
    Clean,
    Conflicts,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeReport {
    pub outcome: MergeOutcome,
    pub ours: ObjectId,
    pub theirs: ObjectId,
    pub base: ObjectId,
    pub commit: Option<ObjectId>,
    pub conflicts: Vec<String>,
}

/// Persisted merge state for `merge --abort` and the final merge commit.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MergeState {
    pub ours: String,
    pub theirs: String,
    pub base: String,
    pub target: String,
    pub generation: u64,
    #[serde(default)]
    pub conflicts: Vec<String>,
    /// Blob id the index held for each conflicted path right after the merge.
    /// A commit is refused while the index still has these ids (unresolved).
    #[serde(default)]
    pub conflict_ids: BTreeMap<String, String>,
}

/// Result of `gc --pack` (D14). Loose objects are kept; only a pack and its
/// index are added.
#[derive(Clone, Debug)]
pub struct PackReport {
    pub loose_objects: usize,
    pub packed_objects: usize,
    pub pack_id: String,
    pub pack_bytes: u64,
    pub index_bytes: u64,
    pub dry_run: bool,
    pub delta: bool,
}

/// Result of `gc --prune-packed` (D14-F). Loose copies whose content is
/// verified to exist in a pack are removed; everything else is kept.
#[derive(Clone, Debug)]
pub struct PrunePackedReport {
    /// Loose objects at the start of the run.
    pub loose_objects: usize,
    /// Loose objects that also appear in a pack index.
    pub candidates: usize,
    /// Loose copies actually deleted.
    pub removed: usize,
    /// Candidates whose packed copy failed verification (kept).
    pub unverified: Vec<ObjectId>,
    /// Candidates that could not be deleted because the file was busy (kept).
    pub busy: Vec<ObjectId>,
    pub dry_run: bool,
}

/// Result of `gc --compact` (D14-G5): every pack merged into one.
#[derive(Clone, Debug)]
pub struct CompactReport {
    pub old_packs: usize,
    pub objects_before: usize,
    pub objects_after: usize,
    pub removed_duplicates: usize,
    /// Old pack / index files deleted.
    pub retired: usize,
    pub pack_id: String,
    pub pack_bytes: u64,
    pub index_bytes: u64,
    pub bytes_before: u64,
    /// The rewritten pack is v2 with deltas enabled.
    pub delta: bool,
    pub dry_run: bool,
}

/// How `gc` writes packs: v1, v2 with deltas, or "keep what the input used".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeltaMode {
    /// Write v1 and never use deltas.
    Off,
    /// Write v2 and try deltas only when the input already used v2.
    Preserve,
    /// Write v2 and try deltas.
    On,
}

impl DeltaMode {
    fn resolve(self, input_uses_delta: bool) -> bool {
        match self {
            DeltaMode::Off => false,
            DeltaMode::Preserve => input_uses_delta,
            DeltaMode::On => true,
        }
    }
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub id: ObjectId,
    pub commit: Commit,
}

/// One readable commit, used by `metro recover --list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitSummary {
    pub id: ObjectId,
    pub timestamp_ns: i64,
    pub tz_offset_min: i32,
    pub author: String,
    pub message: String,
}

/// Result of `metro index migrate` (M-21).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexMigration {
    /// A backup (`index.v1.bak`) was written.
    pub backed_up: bool,
    pub entries: usize,
    /// The input was a v1 index whose base could not be proven.
    pub base_assumed: bool,
}

/// How `metro index rebase` resolves paths changed on both sides.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum IndexRebaseStrategy {
    /// Report the conflicts and leave the index untouched (default).
    #[default]
    Abort,
    /// Keep the staged (index) side for conflicting paths.
    Ours,
    /// Take the new HEAD side for conflicting paths.
    Theirs,
}

#[derive(Clone, Debug, Default)]
pub struct IndexRebaseOptions {
    /// Explicit base commit. Required when the index base cannot be proven
    /// (v1 `base_assumed`).
    pub from: Option<String>,
    pub strategy: IndexRebaseStrategy,
    /// Drop staged changes and rebuild the index from HEAD (worktree is kept).
    pub discard_staged: bool,
}

/// Result of `metro index rebase`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexRebaseReport {
    pub base: ObjectId,
    pub head: ObjectId,
    pub entries: usize,
    /// Entries carried over from the staged side (differ from the new base).
    pub staged: usize,
    /// Paths changed on both sides (empty on success unless resolved).
    pub conflicts: Vec<String>,
    pub resolution: Option<IndexRebaseStrategy>,
    pub discarded: bool,
}

/// Content identity used by `index rebase`: stat fields are ignored.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RebaseKey {
    mode: FileMode,
    id: ObjectId,
}

fn rebase_key(entry: &IndexEntry) -> RebaseKey {
    RebaseKey {
        mode: entry.mode,
        id: entry.blob_id,
    }
}

/// Stable 64-bit key for a path, used only for delta base hints
/// (`metro_vrw::pack::DeltaHints`). Not part of any on-disk format.
fn delta_path_key(path: &str) -> u64 {
    let digest = blake3::hash(path.as_bytes());
    let mut key = [0u8; 8];
    key.copy_from_slice(&digest.as_bytes()[..8]);
    u64::from_le_bytes(key)
}

#[derive(Debug)]
pub struct Repository {
    root: PathBuf,
    metro_dir: PathBuf,
    config: RepoConfig,
    store: ObjectStore,
    vrw: Vrw,
    refs: RefStore,
    central_line: LineId,
    lines: LineStore,
    line_id: LineId,
    lock_timeout: Duration,
    workers: Option<usize>,
}

impl Repository {
    pub fn init(
        root: impl AsRef<Path>,
        user_name: impl Into<String>,
        user_email: impl Into<String>,
    ) -> Result<Self, CoreError> {
        Self::init_named(root, ".metro", user_name, user_email)
    }

    /// Initialize with an explicit durability policy (D30).
    pub fn init_with_durability(
        root: impl AsRef<Path>,
        user_name: impl Into<String>,
        user_email: impl Into<String>,
        durability: Durability,
    ) -> Result<Self, CoreError> {
        Self::init_named_with_durability(root, ".metro", user_name, user_email, durability)
    }

    /// Initialize a repository whose metadata directory is not `.metro`
    /// (used by sidelines, which use `.metro_sideline`).
    pub fn init_named(
        root: impl AsRef<Path>,
        metro_name: &str,
        user_name: impl Into<String>,
        user_email: impl Into<String>,
    ) -> Result<Self, CoreError> {
        Self::init_named_with_durability(
            root,
            metro_name,
            user_name,
            user_email,
            Durability::Critical,
        )
    }

    pub fn init_named_with_durability(
        root: impl AsRef<Path>,
        metro_name: &str,
        user_name: impl Into<String>,
        user_email: impl Into<String>,
        durability: Durability,
    ) -> Result<Self, CoreError> {
        let root = root.as_ref().to_path_buf();
        let metro_dir = root.join(metro_name);
        let config_path = metro_dir.join("config.toml");
        let lock = WriterLock::acquire(&metro_dir)?;
        if config_path.is_file() {
            return Err(CoreError::AlreadyInitialized);
        }

        let line_id = generate_line_id();
        let mut config = RepoConfig::new(line_id, user_name, user_email);
        config.set_durability(durability);

        fs::create_dir_all(metro_dir.join("objects").join("tmp"))?;
        fs::create_dir_all(metro_dir.join("locks"))?;
        fs::create_dir_all(metro_dir.join("refs").join("lines"))?;
        fs::create_dir_all(metro_dir.join("audit"))?;
        fs::create_dir_all(metro_dir.join("tmp"))?;
        let line_dir = metro_dir.join("lines").join(line_id.to_hex());
        fs::create_dir_all(&line_dir)?;
        Index::empty(line_id).write(&line_dir.join("index"))?;
        // Write the unborn ref so a later missing ref file is detectable as
        // corruption instead of looking like a fresh repository.
        RefStore::new(&metro_dir, line_id).write(None, Ref::UNBORN)?;
        let lines = LineStore::new(&metro_dir);
        lines.ensure_central(line_id)?;
        lines.write_current(line_id)?;
        config.save(&config_path)?;
        drop(lock);

        Self::open_named(&root, metro_name)
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self, CoreError> {
        Self::open_named(root, ".metro")
    }

    pub fn open_named(root: impl AsRef<Path>, metro_name: &str) -> Result<Self, CoreError> {
        let root = root.as_ref().to_path_buf();
        let metro_dir = root.join(metro_name);
        let config_path = metro_dir.join("config.toml");
        if !config_path.is_file() {
            return Err(CoreError::NotInitialized);
        }
        let config = RepoConfig::load(&config_path)?;
        let central_line = config.line_id()?;
        let store =
            ObjectStore::with_durability(&metro_dir, config.max_object_size, config.durability());
        let vrw = Vrw::open_named(
            &root,
            metro_name,
            VrwPolicy {
                durability: config.durability(),
            },
            config.max_object_size,
        )?;
        let lines = LineStore::new(&metro_dir);
        let line_id = lines.current(central_line)?;
        let refs = RefStore::with_durability(&metro_dir, line_id, config.durability());
        Ok(Self {
            root,
            metro_dir,
            config,
            store,
            vrw,
            refs,
            central_line,
            lines,
            line_id,
            lock_timeout: Duration::ZERO,
            workers: None,
        })
    }

    /// Set how long write commands wait for the writer lock.
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
        self
    }

    /// Set the number of add workers (1..=64). Overrides `METRO_WORKERS`.
    pub fn with_workers(mut self, workers: usize) -> Self {
        self.workers = Some(workers.clamp(1, 64));
        self
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn metro_dir(&self) -> &Path {
        &self.metro_dir
    }

    pub fn config(&self) -> &RepoConfig {
        &self.config
    }

    pub fn durability(&self) -> Durability {
        self.config.durability()
    }

    /// Repository config format version (M-11).
    pub fn format_version(&self) -> u32 {
        self.config.format_version
    }

    /// Version `metro migrate` targets.
    pub fn target_format_version(&self) -> u32 {
        crate::config::CONFIG_FORMAT_VERSION_V2
    }

    /// Files at or above this size are chunked (M-5).
    pub fn chunk_threshold_bytes(&self) -> u64 {
        self.config.chunk_threshold_bytes
    }

    /// Change the chunking threshold and persist `config.toml`.
    ///
    /// The wire format does not change, but files whose size crosses the new
    /// threshold get a different ObjectId (blob vs chunk list) when staged
    /// again. Old history remains readable.
    pub fn set_chunk_threshold_bytes(&mut self, bytes: u64) -> Result<(), CoreError> {
        if bytes == 0 || bytes > u64::from(self.config.max_object_size) {
            return Err(CoreError::Config(format!(
                "chunk_threshold_bytes must be between 1 and max_object_size ({})",
                self.config.max_object_size
            )));
        }
        let previous = self.config.chunk_threshold_bytes;
        self.config.chunk_threshold_bytes = bytes;
        let config_path = self.metro_dir.join("config.toml");
        self.config.save(&config_path)?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            &format!("config.chunk_threshold_bytes={previous}->{bytes}"),
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(())
    }

    /// Change the repository durability mode and persist `config.toml`.
    /// This does not retroactively make old writes durable.
    pub fn set_durability(&mut self, durability: Durability) -> Result<(), CoreError> {
        self.config.set_durability(durability);
        self.store.set_durability(durability);
        self.vrw.set_policy(VrwPolicy { durability });
        let config_path = self.metro_dir.join("config.toml");
        self.config.save(&config_path)
    }

    pub fn store(&self) -> &ObjectStore {
        &self.store
    }

    pub fn refs(&self) -> &RefStore {
        &self.refs
    }

    pub fn line_id(&self) -> LineId {
        self.line_id
    }

    /// Name of the selected line (used for user-facing output).
    pub fn current_line_name(&self) -> Result<String, CoreError> {
        Ok(self.line_meta(&self.line_id.to_hex())?.name)
    }

    pub fn sideline_id(&self) -> Option<String> {
        self.config.sideline_id.clone()
    }

    pub fn set_sideline_id(&mut self, id: impl Into<String>) -> Result<(), CoreError> {
        self.config.sideline_id = Some(id.into());
        self.config.validate()?;
        self.config.save(&self.metro_dir.join("config.toml"))?;
        Ok(())
    }

    pub fn central_line_id(&self) -> LineId {
        self.central_line
    }

    pub fn line_store(&self) -> &LineStore {
        &self.lines
    }

    /// Switch this handle to another line. The worktree is not touched; use
    /// `change_line` for a checkout switch.
    pub fn select_line(mut self, id: LineId) -> Result<Self, CoreError> {
        if id != self.central_line && self.lines.read(id)?.is_none() {
            return Err(CoreError::LineNotFound(id.to_hex()));
        }
        self.line_id = id;
        self.refs = RefStore::with_durability(&self.metro_dir, id, self.durability());
        Ok(self)
    }

    pub fn resolve_line(&self, spec: &str) -> Result<LineId, CoreError> {
        self.lines.resolve(spec, self.central_line)
    }

    pub fn line_head(&self, id: LineId) -> Result<ObjectId, CoreError> {
        Ok(RefStore::new(&self.metro_dir, id)
            .read()?
            .map(|reference| reference.head)
            .unwrap_or(ObjectId::ZERO))
    }

    pub fn list_lines(&self) -> Result<Vec<LineMeta>, CoreError> {
        let mut metas = self.lines.list()?;
        if !metas
            .iter()
            .any(|meta| meta.id == self.central_line.to_hex())
        {
            metas.push(LineMeta::new(
                self.central_line,
                line::CENTRAL_NAME,
                "",
                "",
                0,
            ));
            metas.sort_by(|left, right| left.name.cmp(&right.name));
        }
        Ok(metas)
    }

    /// Ended lines, keyed by line id, sorted by id.
    pub fn list_tombstones(&self) -> Result<Vec<(String, line::Tombstone)>, CoreError> {
        Ok(self.lines.read_tombstones()?.lines.into_iter().collect())
    }

    pub fn line_meta(&self, spec: &str) -> Result<LineMeta, CoreError> {
        let id = self.resolve_line(spec)?;
        match self.lines.read(id)? {
            Some(meta) => Ok(meta),
            // Only the implicit central line can lack a line.toml.
            None => Ok(LineMeta::new(id, line::CENTRAL_NAME, "", "", 0)),
        }
    }

    /// Create a line forked from `from` (default: the selected line's HEAD).
    pub fn add_line(&self, name: &str, from: Option<&str>) -> Result<LineMeta, CoreError> {
        self.with_repo_tx(|tx| self.add_line_locked(tx, name, from))
    }

    fn add_line_locked(
        &self,
        tx: &metro_vrw::Tx<'_>,
        name: &str,
        from: Option<&str>,
    ) -> Result<LineMeta, CoreError> {
        line::validate_name(name)?;
        if self.lines.find_by_name(name)?.is_some() {
            return Err(CoreError::LineExists(name.to_owned()));
        }
        let source_head = match from {
            Some(revision) => self.resolve_revision(revision)?,
            None => self.head()?,
        };
        let source_name = self
            .lines
            .read(self.line_id)?
            .map(|meta| meta.name)
            .unwrap_or_else(|| line::CENTRAL_NAME.to_owned());
        self.create_line_locked(tx, name, source_head, &source_name)
    }

    /// Create a line whose ref starts at an already resolved `source_head`.
    ///
    /// `add_line` / `add_branchline` resolve a revision first; copy and adopt
    /// pass the source branchline HEAD (which may be zero for an empty line).
    fn create_line_locked(
        &self,
        tx: &metro_vrw::Tx<'_>,
        name: &str,
        source_head: ObjectId,
        source_name: &str,
    ) -> Result<LineMeta, CoreError> {
        line::validate_name(name)?;
        if self.lines.find_by_name(name)?.is_some() {
            return Err(CoreError::LineExists(name.to_owned()));
        }
        let id = generate_line_id();
        let generation = if source_head.is_zero() { 0 } else { 1 };
        RefStore::new(&self.metro_dir, id).write(
            None,
            Ref {
                head: source_head,
                generation,
            },
        )?;
        let mut index = self.rebuild_index(source_head, generation)?;
        index.line_id = id;
        self.write_index_file_tx(tx, &index, &self.lines.line_dir(id).join("index"))?;
        let parent = if source_head.is_zero() {
            String::new()
        } else {
            format!("{source_head}")
        };
        let meta = LineMeta::new(id, name, parent, source_name, now_ns());
        self.lines.write(&meta)?;
        let _ =
            crate::audit::record_with(&self.metro_dir, "line.add", source_head, self.durability());
        Ok(meta)
    }

    pub fn rename_line(&self, spec: &str, new_name: &str) -> Result<LineMeta, CoreError> {
        line::validate_name(new_name)?;
        let _repo = self.repo_lock()?;
        let id = self.resolve_line(spec)?;
        if let Some(existing) = self.lines.find_by_name(new_name)? {
            if existing.id != id.to_hex() {
                return Err(CoreError::LineExists(new_name.to_owned()));
            }
        }
        let mut meta = match self.lines.read(id)? {
            Some(meta) => meta,
            None => self.lines.ensure_central(self.central_line)?,
        };
        meta.name = new_name.to_owned();
        self.lines.write(&meta)?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "line.rename",
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(meta)
    }

    /// Switch the worktree and index to another line. The ref is not moved.
    pub fn change_line(&self, spec: &str, force: bool) -> Result<LineMeta, CoreError> {
        if self.root.join(branchline::BRANCHLINE_DIR).is_dir() {
            return Err(CoreError::NotImplemented(
                "change inside a branchline is not supported",
            ));
        }
        let _repo = self.repo_lock()?;
        self.complete_pending_change()?;
        let target = self.resolve_line(spec)?;
        let meta = self.line_meta(spec)?;
        if target == self.line_id {
            // Re-run the checkout so an interrupted switch can be repaired.
            self.with_line_tx(|tx| {
                self.recover_locked(tx)?;
                let state = self.ref_state()?;
                let entries = self.tree_entries_at(state.head)?;
                let index = self.checkout_entries(
                    &entries,
                    self.line_id,
                    state.head,
                    state.generation,
                    force,
                )?;
                self.write_index_file_tx(tx, &index, &self.index_path())?;
                Ok(())
            })?;
            return Ok(meta);
        }

        let target_state = RefStore::new(&self.metro_dir, target)
            .read()?
            .ok_or_else(|| CoreError::CorruptRef("ref file is missing".to_owned()))?;
        let _target_lock = self.vrw.lock(Scope::Line(target))?;

        let (entries, mounts) = self.tree_entries_and_mounts_at(target_state.head)?;
        let index = self.checkout_entries(
            &entries,
            target,
            target_state.head,
            target_state.generation,
            force,
        )?;
        index.write_with(
            &self.lines.line_dir(target).join("index"),
            self.durability(),
        )?;
        self.checkout_mounts(&mounts, force)?;
        self.lines.write_current_next(target)?;
        atomic_replace_with(
            &self.lines.current_next_path(),
            &self.lines.current_path(),
            self.durability(),
        )?;
        self.lines.remove_current_next()?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "line.change",
            target_state.head,
            self.durability(),
        );
        Ok(meta)
    }

    /// Point this handle at a different worktree root (used by branchlines).
    pub fn with_root(mut self, root: PathBuf) -> Self {
        self.root = root;
        self
    }

    /// Open an external checkout created by `add_branchline`.
    ///
    /// The central repository is derived from the checkout location
    /// (`<central>/.metro/branches/<name>`), not from the stored path. This
    /// keeps copied repositories self-contained and prevents a copied checkout
    /// from writing into the repository it was copied from.
    pub fn open_branchline(branch_dir: &Path) -> Result<Self, CoreError> {
        let branch_dir = branch_dir.to_path_buf();
        let config =
            BranchlineConfig::read(&branch_dir)?.ok_or_else(|| CoreError::NotInitialized)?;
        let expected_metro = branch_dir.join("..").join("..");
        let expected_metro = fs::canonicalize(&expected_metro).unwrap_or(expected_metro);
        let configured = PathBuf::from(&config.repo);
        let configured = if configured.is_absolute() {
            configured
        } else {
            branch_dir.join(configured)
        };
        let configured = fs::canonicalize(&configured).unwrap_or(configured);
        if configured != expected_metro {
            return Err(CoreError::Config(format!(
                "branchline {} points to {} instead of {}; refusing to use it",
                branch_dir.display(),
                configured.display(),
                expected_metro.display()
            )));
        }
        let central_root = expected_metro
            .parent()
            .ok_or_else(|| CoreError::Config("branchline repo path has no parent".to_owned()))?;
        let central = Repository::open(central_root)?;
        if let Some(expected) = &config.central_id {
            if central.central_line_id().to_hex() != *expected {
                return Err(CoreError::Config(format!(
                    "branchline {} belongs to a different repository; refusing to write to {}",
                    branch_dir.display(),
                    central_root.display()
                )));
            }
        }
        let line_id = LineId::from_hex(&config.line_id).map_err(|_| CoreError::InvalidLineId)?;
        Ok(central.select_line(line_id)?.with_root(branch_dir))
    }

    /// Create an external checkout for a new line under `.metro/branches/<name>`.
    pub fn add_branchline(
        &self,
        name: &str,
        from: Option<&str>,
    ) -> Result<BranchlineEntry, CoreError> {
        line::validate_name(name)?;
        if self.root.join(branchline::BRANCHLINE_DIR).is_dir() {
            return Err(CoreError::NotImplemented(
                "nested branchlines are not supported",
            ));
        }
        self.with_repo_tx(|tx| {
            let mut registry = Branchlines::read(&self.metro_dir)?;
            if registry.branches.contains_key(name) {
                return Err(CoreError::LineExists(name.to_owned()));
            }
            let meta = self.add_line_locked(tx, name, from)?;
            let id = LineId::from_hex(&meta.id).map_err(|_| CoreError::InvalidLineId)?;
            let branch_dir = self.metro_dir.join("branches").join(name);
            fs::create_dir_all(&branch_dir)?;
            let config = BranchlineConfig {
                repo: "../..".to_owned(),
                line_id: meta.id.clone(),
                name: name.to_owned(),
                central_id: Some(self.central_line_id().to_hex()),
            };
            config.write(&branch_dir)?;

            let central_root = self
                .metro_dir
                .parent()
                .ok_or_else(|| CoreError::Config("metro dir has no parent directory".to_owned()))?;

            // Fork every sideline that belongs to the source revision.
            let source_head = if meta.parent.is_empty() {
                ObjectId::ZERO
            } else {
                ObjectId::from_hex(&meta.parent).map_err(|_| CoreError::InvalidLineId)?
            };
            let mounts = self.tree_entries_and_mounts_at(source_head)?.1;
            for mount in &mounts {
                let source = worktree::safe_worktree_path(&self.root, &mount.path)?;
                let sidecar = source.join(sideline::SIDELINE_DIR);
                if !sidecar.is_dir() {
                    continue;
                }
                let destination = worktree::safe_worktree_path(&branch_dir, &mount.path)?
                    .join(sideline::SIDELINE_DIR);
                copy_dir_all(&sidecar, &destination)?;
                let fork_root = destination
                    .parent()
                    .ok_or_else(|| CoreError::InvalidPath(mount.path.clone()))?;
                let mut fork = Repository::open_named(fork_root, sideline::SIDELINE_DIR)?;
                if let Some(original) = fork.sideline_id() {
                    fork.set_sideline_id(format!("{}-{original}", meta.id))?;
                }
            }
            self.write_branchline_sideline_registry(&branch_dir, &meta.id)?;

            let view = Repository::open(central_root)?
                .select_line(id)?
                .with_root(branch_dir.clone());
            view.checkout_inner("HEAD", false)?;
            let head = view.head()?;

            let entry = BranchlineEntry {
                name: name.to_owned(),
                line_id: meta.id,
                path: branch_dir.display().to_string(),
            };
            registry.branches.insert(name.to_owned(), entry.clone());
            registry.write(&self.metro_dir)?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "branchline.add",
                head,
                self.durability(),
            );
            Ok(entry)
        })
    }

    /// Copy a registered branchline checkout to a new one.
    ///
    /// `dst` is either a new branchline name (the checkout is created under
    /// `.metro/branches/<dst>`) or an absolute path directly under that
    /// directory. The copy gets a fresh line id, and every fork sideline id is
    /// re-prefixed from the source line id to the new one.
    pub fn copy_branchline(&self, src: &str, dst: &str) -> Result<BranchlineEntry, CoreError> {
        if self.root.join(branchline::BRANCHLINE_DIR).is_dir() {
            return Err(CoreError::NotImplemented(
                "copy inside a branchline is not supported",
            ));
        }
        self.with_repo_tx(|tx| {
            let mut registry = Branchlines::read(&self.metro_dir)?;
            let source_entry = registry
                .branches
                .get(src)
                .cloned()
                .ok_or_else(|| CoreError::Config(format!("unknown branchline: {src}")))?;
            let source_dir = self.metro_dir.join("branches").join(src);
            if !source_dir.is_dir() {
                return Err(CoreError::Config(format!(
                    "branchline {src} has no checkout at {}",
                    source_dir.display()
                )));
            }
            let (destination, name) = self.resolve_branchline_destination(dst)?;
            if registry.branches.contains_key(&name) {
                return Err(CoreError::LineExists(name));
            }
            if destination.exists() {
                if !destination.is_dir() {
                    return Err(CoreError::Config(format!(
                        "branchline destination is not a directory: {}",
                        destination.display()
                    )));
                }
                if fs::read_dir(&destination)?.next().is_some() {
                    return Err(CoreError::Config(format!(
                        "branchline destination is not empty: {}",
                        destination.display()
                    )));
                }
            }

            let old_id =
                LineId::from_hex(&source_entry.line_id).map_err(|_| CoreError::InvalidLineId)?;
            let source_head = self.line_head(old_id)?;
            let source_name = self
                .lines
                .read(old_id)?
                .map(|meta| meta.name)
                .unwrap_or_else(|| src.to_owned());
            let meta = self.create_line_locked(tx, &name, source_head, &source_name)?;

            copy_dir_all(&source_dir, &destination)?;
            let config = BranchlineConfig {
                repo: "../..".to_owned(),
                line_id: meta.id.clone(),
                name: name.clone(),
                central_id: Some(self.central_line_id().to_hex()),
            };
            config.write(&destination)?;
            self.rewrite_fork_sideline_prefix(&destination, &source_entry.line_id, &meta.id)?;
            self.write_branchline_sideline_registry(&destination, &meta.id)?;
            self.copy_fork_pack_dirs(&source_entry.line_id, &meta.id)?;

            let entry = BranchlineEntry {
                name: name.clone(),
                line_id: meta.id,
                path: destination.display().to_string(),
            };
            registry.branches.insert(name, entry.clone());
            registry.write(&self.metro_dir)?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "branchline.copy",
                source_head,
                self.durability(),
            );
            Ok(entry)
        })
    }

    /// Register an existing copied checkout under `.metro/branches`.
    ///
    /// The checkout must carry a `.metro_branchline/branchline.toml` pointing
    /// at this repository. When its line id is already in use (the usual case
    /// for a raw copy), a fresh line id is assigned and fork sideline ids are
    /// re-prefixed, exactly like [`Repository::copy_branchline`].
    pub fn adopt_branchline(
        &self,
        name: &str,
        checkout: &Path,
    ) -> Result<BranchlineEntry, CoreError> {
        line::validate_name(name)?;
        let checkout = fs::canonicalize(checkout).map_err(|_| {
            CoreError::Config(format!(
                "branchline checkout does not exist: {}",
                checkout.display()
            ))
        })?;
        let branches_root = self.metro_dir.join("branches");
        let canonical_root = fs::canonicalize(&branches_root).map_err(|_| {
            CoreError::Config("repository has no .metro/branches directory".to_owned())
        })?;
        if checkout.parent() != Some(canonical_root.as_path()) {
            return Err(CoreError::Config(format!(
                "branchline checkout must be directly under {}",
                canonical_root.display()
            )));
        }
        let directory_name = checkout
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| CoreError::InvalidPath(checkout.display().to_string()))?;
        if directory_name != name {
            return Err(CoreError::Config(format!(
                "branchline checkout directory {directory_name:?} does not match <name> {name:?}"
            )));
        }
        let config = BranchlineConfig::read(&checkout)?.ok_or_else(|| {
            CoreError::Config(format!(
                "{} is not a branchline checkout (missing .metro_branchline/branchline.toml)",
                checkout.display()
            ))
        })?;
        let configured = PathBuf::from(&config.repo);
        let configured = if configured.is_absolute() {
            configured
        } else {
            checkout.join(configured)
        };
        let configured = fs::canonicalize(&configured).unwrap_or(configured);
        let expected = fs::canonicalize(&self.metro_dir).unwrap_or_else(|_| self.metro_dir.clone());
        if configured != expected {
            return Err(CoreError::Config(format!(
                "branchline points to {} instead of this repository",
                configured.display()
            )));
        }
        if let Some(central_id) = &config.central_id {
            if *central_id != self.central_line_id().to_hex() {
                return Err(CoreError::Config(
                    "branchline belongs to a different repository".to_owned(),
                ));
            }
        }

        self.with_repo_tx(|tx| {
            let mut registry = Branchlines::read(&self.metro_dir)?;
            if registry.branches.contains_key(name) {
                return Err(CoreError::LineExists(name.to_owned()));
            }
            for entry in registry.branches.values() {
                let candidate = self.metro_dir.join("branches").join(&entry.name);
                if let Ok(candidate) = fs::canonicalize(candidate) {
                    if candidate == checkout {
                        return Err(CoreError::Config(format!(
                            "checkout is already registered as branchline {}",
                            entry.name
                        )));
                    }
                }
            }

            let old_id = LineId::from_hex(&config.line_id).map_err(|_| CoreError::InvalidLineId)?;
            let duplicate = old_id == self.central_line
                || registry
                    .branches
                    .values()
                    .any(|entry| entry.line_id == config.line_id)
                || self.lines.read(old_id)?.is_some();
            let (line_id, head) = if duplicate {
                let head = self.line_head(old_id)?;
                let source_name = self
                    .lines
                    .read(old_id)?
                    .map(|meta| meta.name)
                    .unwrap_or_else(|| config.name.clone());
                let meta = self.create_line_locked(tx, name, head, &source_name)?;
                (meta.id, head)
            } else {
                (config.line_id.clone(), self.line_head(old_id)?)
            };

            let rewritten = BranchlineConfig {
                repo: "../..".to_owned(),
                line_id: line_id.clone(),
                name: name.to_owned(),
                central_id: Some(self.central_line_id().to_hex()),
            };
            rewritten.write(&checkout)?;
            if duplicate {
                self.rewrite_fork_sideline_prefix(&checkout, &config.line_id, &line_id)?;
                self.copy_fork_pack_dirs(&config.line_id, &line_id)?;
            }
            self.write_branchline_sideline_registry(&checkout, &line_id)?;

            let entry = BranchlineEntry {
                name: name.to_owned(),
                line_id,
                path: checkout.display().to_string(),
            };
            registry.branches.insert(name.to_owned(), entry.clone());
            registry.write(&self.metro_dir)?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "branchline.adopt",
                head,
                self.durability(),
            );
            Ok(entry)
        })
    }

    /// Resolve `copy_branchline`'s `dst` to a checkout path and branchline name.
    ///
    /// A valid line name means `.metro/branches/<dst>`. Anything else must be
    /// an absolute path whose parent is exactly `.metro/branches`, because
    /// `open_branchline` derives the central repository from that layout.
    fn resolve_branchline_destination(&self, dst: &str) -> Result<(PathBuf, String), CoreError> {
        if line::validate_name(dst).is_ok() {
            return Ok((self.metro_dir.join("branches").join(dst), dst.to_owned()));
        }
        let path = PathBuf::from(dst);
        if !path.is_absolute() {
            return Err(CoreError::Config(
                "branchline destination must be a name or an absolute path under .metro/branches"
                    .to_owned(),
            ));
        }
        let parent = path
            .parent()
            .ok_or_else(|| CoreError::InvalidPath(dst.to_owned()))?;
        let branches_root = self.metro_dir.join("branches");
        let canonical_root = fs::canonicalize(&branches_root).unwrap_or(branches_root);
        let canonical_parent = fs::canonicalize(parent).map_err(|_| {
            CoreError::Config(format!(
                "branchline destination parent does not exist: {}",
                parent.display()
            ))
        })?;
        if canonical_parent != canonical_root {
            return Err(CoreError::Config(format!(
                "branchline destination must be directly under {}",
                canonical_root.display()
            )));
        }
        let name = path
            .file_name()
            .and_then(|value| value.to_str())
            .ok_or_else(|| CoreError::InvalidPath(dst.to_owned()))?
            .to_owned();
        line::validate_name(&name)?;
        Ok((canonical_parent.join(&name), name))
    }

    pub fn list_branchlines(&self) -> Result<Vec<BranchlineEntry>, CoreError> {
        let registry = Branchlines::read(&self.metro_dir)?;
        Ok(registry
            .branches
            .into_values()
            .map(|mut entry| {
                // The registry stores a path for display only. Derive it from
                // the central repository so a copied repo lists its own copy.
                entry.path = self
                    .metro_dir
                    .join("branches")
                    .join(&entry.name)
                    .display()
                    .to_string();
                entry
            })
            .collect())
    }

    /// Detach a branchline: delete its external checkout and registry entry.
    /// The line, refs, index and objects are kept (history is not deleted).
    pub fn remove_branchline(&self, name: &str, force: bool) -> Result<(), CoreError> {
        let _repo = self.repo_lock()?;
        let mut registry = Branchlines::read(&self.metro_dir)?;
        let entry = registry
            .branches
            .get(name)
            .cloned()
            .ok_or_else(|| CoreError::Config(format!("unknown branchline: {name}")))?;
        let line_id = LineId::from_hex(&entry.line_id).map_err(|_| CoreError::InvalidLineId)?;
        let _line_lock = self.vrw.lock(Scope::Line(line_id))?;

        let branches_root = self.metro_dir.join("branches");
        let branch_dir = branches_root.join(name);
        if branch_dir.exists() {
            let canonical_root = fs::canonicalize(&branches_root)?;
            let canonical = fs::canonicalize(&branch_dir)?;
            if canonical == canonical_root || !canonical.starts_with(&canonical_root) {
                return Err(CoreError::Config(format!(
                    "branchline {name} resolves outside .metro/branches; refusing to delete {}",
                    canonical.display()
                )));
            }
            if let Ok(root) = fs::canonicalize(&self.root) {
                if canonical == root {
                    return Err(CoreError::Config(
                        "run `line branchline remove` from outside the branchline".to_owned(),
                    ));
                }
            }
            if !force {
                let view = Repository::open_branchline(&canonical).map_err(|error| {
                    CoreError::Config(format!(
                        "branchline {name} cannot be inspected ({error}); use --force"
                    ))
                })?;
                let status = view.status()?;
                if !status.staged.is_empty()
                    || !status.unstaged.is_empty()
                    || !status.untracked.is_empty()
                {
                    return Err(CoreError::Config(format!(
                        "branchline {name} has uncommitted changes; commit them or use --force"
                    )));
                }
            }
            fs::remove_dir_all(&canonical)?;
        }
        registry.branches.remove(name);
        registry.write(&self.metro_dir)?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "branchline.remove",
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(())
    }

    /// Preflight for [`Repository::add_sideline`], run before the nested
    /// repository is created.
    ///
    /// Rejects a path that overlaps an existing mount (from the HEAD tree or
    /// from the sideline registry) in either direction, and a path inside
    /// an existing sideline (any ancestor directory, up to the worktree
    /// root, containing a `.metro_sideline` directory).
    fn check_sideline_add_preflight(
        &self,
        relative: &str,
        registry: &Sidelines,
    ) -> Result<(), CoreError> {
        let mut mount_paths: Vec<String> = Vec::new();
        let head = self.ref_state()?.head;
        if !head.is_zero() {
            for mount in self.tree_entries_and_mounts_at(head)?.1 {
                mount_paths.push(mount.path);
            }
        }
        for entry in registry.sidelines.values() {
            mount_paths.push(entry.path.clone());
        }
        for mount_path in &mount_paths {
            if relative == mount_path
                || relative.starts_with(&format!("{mount_path}/"))
                || mount_path.starts_with(&format!("{relative}/"))
            {
                return Err(CoreError::Config(format!(
                    "sideline add {relative} overlaps existing mount {mount_path}"
                )));
            }
        }
        // Ancestor directories of the target (proper prefixes of `relative`)
        // must not themselves be a sideline checkout; the walk includes the
        // worktree root, so adding a sideline inside a sideline repository
        // is rejected as well.
        let mut current = self.root.clone();
        if current.join(sideline::SIDELINE_DIR).is_dir() {
            return Err(CoreError::Config(format!(
                "sideline add {relative} is inside an existing sideline at ."
            )));
        }
        let components: Vec<&str> = relative.split('/').collect();
        let mut prefix = String::new();
        for component in components.iter().take(components.len().saturating_sub(1)) {
            if !prefix.is_empty() {
                prefix.push('/');
            }
            prefix.push_str(component);
            current.push(component);
            if current.join(sideline::SIDELINE_DIR).is_dir() {
                return Err(CoreError::Config(format!(
                    "sideline add {relative} is inside an existing sideline at {prefix}"
                )));
            }
        }
        Ok(())
    }

    /// Turn a subdirectory into an independent sideline repository.
    ///
    /// When `<path>` has committed history, that history is split into the new
    /// repository: every first-parent commit whose subtree at `<path>` changed
    /// is replayed oldest first, reusing the parent's tree/blob ids (the object
    /// ids are content-addressed, so the nested HEAD keeps the exact subtree
    /// tree id). Paths with no committed history fall back to a single
    /// `sideline init` snapshot, as before.
    pub fn add_sideline(&self, path: &str) -> Result<SidelineEntry, CoreError> {
        let relative = worktree::normalize_relative(path)?;
        if relative.is_empty() {
            return Err(CoreError::InvalidPath(path.to_owned()));
        }
        let full = worktree::safe_worktree_path(&self.root, &relative)?;
        let metadata = fs::symlink_metadata(&full)?;
        if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
            return Err(CoreError::SymlinkUnsupported(relative));
        }
        if !metadata.is_dir() {
            return Err(CoreError::InvalidPath(relative));
        }
        if full.join(sideline::SIDELINE_DIR).exists() {
            return Err(CoreError::SidelineExists(relative));
        }
        if self.config.format_version < crate::config::CONFIG_FORMAT_VERSION_V2 {
            return Err(CoreError::Config(
                "run `metro migrate` before adding a sideline".to_owned(),
            ));
        }
        self.with_repo_line_tx(|tx| {
            let mut registry = Sidelines::read(&self.metro_dir)?;
            // Reject overlaps with existing mounts (and nested sidelines)
            // before creating anything, so a refused add leaves no nested
            // directory, no registry entry and no staged index change.
            self.check_sideline_add_preflight(&relative, &registry)?;

            let id = generate_line_id();
            let mut nested_created = false;
            let mut inserted_id: Option<String> = None;
            let mut index_written = false;
            let outcome = (|| {
                nested_created = true;
                let mut nested = Repository::init_named(
                    &full,
                    sideline::SIDELINE_DIR,
                    self.config.user.name.clone(),
                    self.config.user.email.clone(),
                )?;
                nested.set_sideline_id(id.to_hex())?;
                let head = match self.split_sideline_history(&nested, &relative)? {
                    Some(head) => head,
                    None => {
                        eprintln!(
                            "note: {relative} has no committed history; creating a sideline snapshot commit"
                        );
                        if !worktree::list_files(&full)?.is_empty() {
                            nested.add_paths(&[".".to_owned()])?;
                            nested.commit("sideline init")?
                        } else {
                            nested.commit_empty("sideline init")?
                        }
                    }
                };

                let entry = SidelineEntry {
                    id: id.to_hex(),
                    name: relative.clone(),
                    path: relative.clone(),
                    created_ns: now_ns(),
                    merged_into: None,
                };
                registry.sidelines.insert(entry.id.clone(), entry.clone());
                inserted_id = Some(entry.id.clone());
                registry.write(&self.metro_dir)?;
                // The registry entry now exists, so the central pack can be
                // written as part of `add`.
                self.pack_sideline(&relative)?;

                // Replace the directory's files with a single Mount entry in the
                // parent line. The index drops everything under the path.
                let mut index = self.read_index()?;
                index.remove_prefix(&relative);
                index_written = true;
                self.write_index_file_tx(tx, &index, &self.index_path())?;
                self.commit_with_tx(
                    tx,
                    &format!("sideline add {relative}"),
                    &[MountEntry {
                        path: relative.clone(),
                        head,
                    }],
                    true,
                    None,
                    &[],
                    false,
                )?;
                let _ = crate::audit::record_with(
                    &self.metro_dir,
                    "sideline.add",
                    head,
                    self.durability(),
                );
                Ok(entry)
            })();
            match outcome {
                Ok(entry) => Ok(entry),
                Err(error) => {
                    // Best-effort rollback of the mutation sequence above:
                    // drop the nested repository and its central pack,
                    // unregister the sideline, and (only if the parent index
                    // was already rewritten) rebuild it from HEAD so a
                    // phantom staged deletion cannot survive into the next
                    // plain commit.
                    if nested_created {
                        let _ =
                            metro_vrw::remove_dir_all(&full.join(sideline::SIDELINE_DIR));
                    }
                    if let Some(inserted) = &inserted_id {
                        let _ = metro_vrw::remove_dir_all(&sideline::pack_dir(
                            &self.metro_dir,
                            inserted,
                        ));
                        registry.sidelines.remove(inserted);
                        let _ = registry.write(&self.metro_dir);
                    }
                    if index_written {
                        let _ = (|| -> Result<(), CoreError> {
                            let ref_state = self.ref_state()?;
                            let rebuilt =
                                self.rebuild_index(ref_state.head, ref_state.generation)?;
                            self.write_index_file_tx(tx, &rebuilt, &self.index_path())
                        })();
                    }
                    Err(error)
                }
            }
        })
    }

    /// Split the parent's `<relative>` history into the freshly initialized
    /// `nested` repository.
    ///
    /// Returns the replayed nested HEAD, or `None` when `<relative>` has no
    /// committed subtree at the parent HEAD (nothing to split; the caller
    /// falls back to a single snapshot commit).
    fn split_sideline_history(
        &self,
        nested: &Repository,
        relative: &str,
    ) -> Result<Option<ObjectId>, CoreError> {
        let parent_head = self.head()?;
        if parent_head.is_zero() {
            return Ok(None);
        }
        let Some(head_subtree) =
            self.subtree_at(self.read_commit(parent_head)?.tree(), relative)?
        else {
            return Ok(None);
        };

        // First parents, oldest first. `log` walks the same chain newest
        // first; replaying it in order keeps the original parent order.
        let mut history = Vec::new();
        let mut current = parent_head;
        while !current.is_zero() {
            history.push(current);
            let commit = self.read_commit(current)?;
            current = commit.parents().first().copied().unwrap_or(ObjectId::ZERO);
        }
        history.reverse();

        let mut replays = Vec::new();
        let mut previous: Option<ObjectId> = None;
        for id in history {
            let commit = self.read_commit(id)?;
            let subtree = self.subtree_at(commit.tree(), relative)?;
            if subtree == previous {
                // This commit did not touch `<relative>`.
                continue;
            }
            if subtree.is_none() && previous.is_none() {
                // Before `<relative>` was first committed. A later deletion
                // (previous is Some) is replayed as an empty tree commit.
                continue;
            }
            replays.push((commit, subtree));
            previous = subtree;
        }

        if replays.is_empty() {
            return Ok(None);
        }

        nested.replay_sideline_commits(self, &replays)?;

        let nested_head = nested.head()?;
        let actual = nested.read_commit(nested_head)?.tree();
        if actual != head_subtree {
            return Err(CoreError::Config(format!(
                "sideline split for {relative} produced tree {actual}, expected {head_subtree}"
            )));
        }
        Ok(Some(nested_head))
    }

    /// The tree id of `relative` (a `/`-separated repo path) inside `tree_id`.
    ///
    /// Returns `None` when the path is absent or is not a directory at that
    /// commit (for example a file, or before it was first committed).
    fn subtree_at(&self, tree_id: ObjectId, relative: &str) -> Result<Option<ObjectId>, CoreError> {
        let mut current = tree_id;
        for component in relative.split('/') {
            let tree = match self.store.read(current)? {
                Object::Tree(tree) => tree,
                _ => return Ok(None),
            };
            let Some(entry) = tree.entries().iter().find(|entry| entry.name == component) else {
                return Ok(None);
            };
            if entry.kind != TreeEntryKind::Tree {
                return Ok(None);
            }
            current = entry.id;
        }
        Ok(Some(current))
    }

    /// Write the replayed commits (oldest first) and move the nested ref.
    ///
    /// Tree/blob objects keep their ids: the parent's objects are read and
    /// rewritten into the nested store unchanged. Commit metadata is copied
    /// from the original commit; signatures are not carried over (the commit
    /// id changes because the nested line id differs).
    fn replay_sideline_commits(
        &self,
        parent: &Repository,
        replays: &[(Commit, Option<ObjectId>)],
    ) -> Result<(), CoreError> {
        let ref_state = self.ref_state()?;
        let generation = ref_state.generation;
        let mut copied = HashSet::new();
        let mut parents: Vec<ObjectId> = Vec::new();
        let mut head = ObjectId::ZERO;
        let mut head_tree = ObjectId::ZERO;
        self.with_line_tx(|tx| {
            for (commit, subtree) in replays {
                let tree = match subtree {
                    Some(tree) => {
                        Self::copy_sideline_objects(parent.store(), *tree, tx, &mut copied)?;
                        *tree
                    }
                    None => write_tree_from_index(tx, &[])?,
                };
                let replayed = Commit::new(
                    std::mem::take(&mut parents),
                    tree,
                    commit.author().clone(),
                    commit.committer().clone(),
                    commit.message(),
                    self.line_id,
                )?;
                head = tx.write_object_deferred(&Object::Commit(replayed))?;
                parents = vec![head];
                head_tree = tree;
            }
            self.verify_new_commit(head.into(), head_tree.into())?;
            tx.flush_pending()?;

            let entries = self.flatten_tree(head_tree)?;
            let next_generation = generation
                .checked_add(1)
                .ok_or_else(|| CoreError::CorruptRef("generation overflow".to_owned()))?;
            let index = Index::new(self.line_id, head, next_generation, now_ns(), entries)?;
            self.write_index_file_tx(tx, &index, &self.index_next_path())?;
            self.write_ref_update_tx(tx, &self.refs, generation, head.into())?;
            self.rename_index_file_tx(tx, &self.index_next_path(), &self.index_path())?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "sideline.split",
                head,
                self.durability(),
            );
            Ok(())
        })
    }

    /// Copy the object graph of one subtree (trees, blobs, chunk lists and
    /// their chunks) from `source` into the writer's store.
    ///
    /// Mount entries are copied as tree entries only: their head commit lives
    /// in the mounted sideline's own store.
    fn copy_sideline_objects(
        source: &ObjectStore,
        id: ObjectId,
        tx: &metro_vrw::Tx<'_>,
        copied: &mut HashSet<ObjectId>,
    ) -> Result<(), CoreError> {
        if !copied.insert(id) {
            return Ok(());
        }
        match source.read(id)? {
            Object::Tree(tree) => {
                for entry in tree.entries() {
                    match entry.kind {
                        TreeEntryKind::Tree | TreeEntryKind::Blob | TreeEntryKind::ChunkList => {
                            Self::copy_sideline_objects(source, entry.id, tx, copied)?;
                        }
                        TreeEntryKind::Mount => {}
                    }
                }
                tx.write_object_deferred(&Object::Tree(tree))?;
            }
            Object::ChunkList(list) => {
                for chunk in list.chunks() {
                    Self::copy_sideline_objects(source, chunk.id, tx, copied)?;
                }
                tx.write_object_deferred(&Object::ChunkList(list))?;
            }
            Object::Blob(blob) => {
                tx.write_object_deferred(&Object::Blob(blob))?;
            }
            Object::Commit(_) => {
                return Err(CoreError::CorruptIndex(format!(
                    "subtree object {id} is a commit"
                )))
            }
        }
        Ok(())
    }

    pub fn list_sidelines(&self) -> Result<Vec<SidelineEntry>, CoreError> {
        let mut entries: Vec<SidelineEntry> = Sidelines::read(&self.metro_dir)?
            .sidelines
            .into_values()
            .collect();
        entries.sort_by(|left, right| left.path.cmp(&right.path));
        Ok(entries)
    }

    /// Copy every sideline object into `.metro/sidelines/<id>/objects` so the
    /// central repository keeps a backup of the sideline history.
    pub fn pack_sideline(&self, path: &str) -> Result<usize, CoreError> {
        let relative = worktree::normalize_relative(path)?;
        let registry = Sidelines::read(&self.metro_dir)?;
        let entry = registry
            .sidelines
            .values()
            .find(|entry| entry.path == relative)
            .ok_or_else(|| CoreError::SidelineNotFound(relative.clone()))?;
        let root = worktree::safe_worktree_path(&self.root, &relative)?;
        let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?;
        let pack_root = self
            .metro_dir
            .join("sidelines")
            .join(&entry.id)
            .join("objects");
        let mut copied = 0;
        for id in nested.store().list_object_ids()? {
            let hex = id.to_hex();
            let destination = pack_root.join(&hex[..2]).join(&hex[2..]);
            if destination.is_file() {
                continue;
            }
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            let bytes = fs::read(nested.store().object_path(id))?;
            atomic_write(&destination, &bytes)?;
            copied += 1;
        }
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "sideline.pack",
            ObjectId::ZERO,
            self.durability(),
        );
        let meta = PackMeta {
            sideline_id: entry.id.clone(),
            line_id: nested.line_id().to_hex(),
            head: format!("{}", nested.head()?),
            generation: nested.ref_state()?.generation,
            packed_ns: now_ns(),
        };
        let text =
            toml::to_string_pretty(&meta).map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(
            &sideline::pack_meta_path(&self.metro_dir, &entry.id),
            text.as_bytes(),
        )?;
        Ok(copied)
    }

    /// Rebuild a deleted sideline checkout from its central pack.
    pub fn restore_sideline(&self, path: &str) -> Result<SidelineEntry, CoreError> {
        let relative = worktree::normalize_relative(path)?;
        let registry = Sidelines::read(&self.metro_dir)?;
        let entry = registry
            .sidelines
            .values()
            .find(|entry| entry.path == relative)
            .cloned()
            .ok_or_else(|| CoreError::SidelineNotFound(relative.clone()))?;
        let root = worktree::safe_worktree_path(&self.root, &relative)?;
        if root.join(sideline::SIDELINE_DIR).exists() {
            return Err(CoreError::SidelineExists(relative));
        }
        let meta_path = sideline::pack_meta_path(&self.metro_dir, &entry.id);
        let text = fs::read_to_string(&meta_path)
            .map_err(|_| CoreError::SidelineNotFound(relative.clone()))?;
        let meta: PackMeta =
            toml::from_str(&text).map_err(|error| CoreError::Config(error.to_string()))?;
        let head = ObjectId::from_hex(&meta.head)
            .map_err(|_| CoreError::CorruptRef("invalid packed head".to_owned()))?;

        fs::create_dir_all(&root)?;
        let mut nested = Repository::init_named(
            &root,
            sideline::SIDELINE_DIR,
            self.config.user.name.clone(),
            self.config.user.email.clone(),
        )?;
        copy_dir_all(
            &sideline::pack_dir(&self.metro_dir, &entry.id).join("objects"),
            &nested.metro_dir().join("objects"),
        )?;
        nested.refs().write(
            Some(Ref::UNBORN),
            Ref {
                head,
                generation: meta.generation,
            },
        )?;
        nested.set_sideline_id(meta.sideline_id)?;
        nested.rebuild_index_from_head()?;
        let _ =
            crate::audit::record_with(&self.metro_dir, "sideline.restore", head, self.durability());
        Ok(entry)
    }

    /// Import a sideline from a pack produced by [`pack_sideline`].
    ///
    /// `pack_dir` is the exported pack directory (`.metro/sidelines/<id>`),
    /// typically copied out of another repository. The pack's head and all
    /// reachable objects are validated first; objects are then copied into
    /// this repository's `.metro/sidelines/<id>`, the checkout is materialized
    /// with its `.metro_sideline`, and the sideline is registered.
    ///
    /// The parent tree is not touched: no Mount entry is written, so the
    /// caller must run `line sideline merge <path>` afterwards.
    pub fn import_sideline(&self, path: &str, pack_dir: &Path) -> Result<SidelineEntry, CoreError> {
        let relative = worktree::normalize_relative(path)?;
        if relative.is_empty() {
            return Err(CoreError::InvalidPath(path.to_owned()));
        }
        let full = worktree::safe_worktree_path(&self.root, &relative)?;
        if full.join(sideline::SIDELINE_DIR).exists() {
            return Err(CoreError::SidelineExists(relative));
        }
        let _repo = self.repo_lock()?;
        let mut registry = Sidelines::read(&self.metro_dir)?;
        if registry
            .sidelines
            .values()
            .any(|entry| entry.path == relative)
        {
            return Err(CoreError::SidelineExists(relative));
        }

        let meta_path = pack_dir.join("pack.toml");
        let text = fs::read_to_string(&meta_path).map_err(|_| {
            CoreError::Config(format!(
                "sideline pack {} has no pack.toml",
                pack_dir.display()
            ))
        })?;
        let meta: PackMeta = toml::from_str(&text)
            .map_err(|error| CoreError::Config(format!("pack.toml: {error}")))?;
        validate_sideline_pack_id(&meta.sideline_id)?;
        if registry.sidelines.contains_key(&meta.sideline_id) {
            return Err(CoreError::SidelineExists(relative));
        }
        let head = ObjectId::from_hex(&meta.head)
            .map_err(|_| CoreError::Config("pack.toml: invalid head".to_owned()))?;
        if head.is_zero() {
            return Err(CoreError::Config(
                "pack.toml: cannot import an unborn sideline".to_owned(),
            ));
        }

        let source = ObjectStore::new(pack_dir, self.config.max_object_size);
        if !source.exists(head) {
            return Err(CoreError::Config(format!(
                "sideline pack {} is missing its head {head}",
                pack_dir.display()
            )));
        }
        if !matches!(source.read(head)?, Object::Commit(_)) {
            return Err(CoreError::Config(format!(
                "sideline pack head {head} is not a commit"
            )));
        }
        let mut roots = crate::reachability::Roots::default();
        roots.push(
            head,
            crate::reachability::RootKind::Tombstone,
            format!("sideline import {}", meta.sideline_id),
        );
        let analysis = crate::reachability::walk(&source, &roots, self.config.max_path_bytes);
        if !analysis.ok() {
            let first = analysis
                .errors
                .first()
                .map(|issue| issue.message.clone())
                .unwrap_or_default();
            return Err(CoreError::Config(format!(
                "sideline pack {} is incomplete: {first}",
                pack_dir.display()
            )));
        }

        // Keep the central backup layout used by pack_sideline.
        let target_pack = sideline::pack_dir(&self.metro_dir, &meta.sideline_id);
        let target = ObjectStore::new(&target_pack, self.config.max_object_size);
        for id in source.list_object_ids()? {
            let object = source.read(id)?;
            metro_vrw::object::write_object(&target, &object)?;
        }
        let target_meta =
            toml::to_string_pretty(&meta).map_err(|error| CoreError::Config(error.to_string()))?;
        metro_vrw::write_internal_file(&target_pack.join("pack.toml"), target_meta.as_bytes())?;

        // Materialize the checkout. init_layout creates the metadata directory
        // through VRW, then Repository::init_named fills in the repo files.
        metro_vrw::init_layout(&full.join(sideline::SIDELINE_DIR))?;
        let mut nested = Repository::init_named(
            &full,
            sideline::SIDELINE_DIR,
            self.config.user.name.clone(),
            self.config.user.email.clone(),
        )?;
        for id in target.list_object_ids()? {
            let object = target.read(id)?;
            metro_vrw::object::write_object(nested.store(), &object)?;
        }
        nested.refs().write(
            Some(Ref::UNBORN),
            Ref {
                head,
                generation: meta.generation,
            },
        )?;
        nested.set_sideline_id(meta.sideline_id.clone())?;
        nested.rebuild_index_from_head()?;

        let entry = SidelineEntry {
            id: meta.sideline_id.clone(),
            name: relative.clone(),
            path: relative.clone(),
            created_ns: now_ns(),
            merged_into: None,
        };
        registry.sidelines.insert(entry.id.clone(), entry.clone());
        registry.write(&self.metro_dir)?;
        let _ =
            crate::audit::record_with(&self.metro_dir, "sideline.import", head, self.durability());
        Ok(entry)
    }

    /// Update the parent's Mount head to the sideline's current HEAD.
    ///
    /// A fork sideline (`[BranchlineID]-[SidelineID]`) is looked up in the
    /// branchline-local registry when it is not in the central registry. When
    /// the original (base) sideline is registered in the central registry, the
    /// fork entry records `merged_into` with that base id.
    pub fn merge_sideline(&self, path: &str) -> Result<MountEntry, CoreError> {
        let relative = worktree::normalize_relative(path)?;
        self.with_line_tx(|tx| {
            let central = Sidelines::read(&self.metro_dir)?;
            let local_dir = self.root.join(branchline::BRANCHLINE_DIR);
            let local_entry = if local_dir.is_dir() {
                Sidelines::read(&local_dir)?
                    .sidelines
                    .values()
                    .find(|entry| entry.path == relative && is_fork_sideline_id(&entry.id))
                    .cloned()
            } else {
                None
            };
            let central_entry = central
                .sidelines
                .values()
                .find(|entry| entry.path == relative)
                .cloned();
            let (entry, in_local) = match (central_entry, local_entry) {
                (Some(entry), _) => (entry, false),
                (None, Some(entry)) => (entry, true),
                (None, None) => return Err(CoreError::SidelineNotFound(relative.clone())),
            };
            let root = worktree::safe_worktree_path(&self.root, &entry.path)?;
            let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?
                .with_lock_timeout(self.lock_timeout);
            let head = nested.head()?;
            if head.is_zero() {
                return Err(CoreError::NoChanges);
            }
            let mount = MountEntry {
                path: relative.clone(),
                head,
            };
            if self
                .tree_entries_and_mounts_at(self.head()?)?
                .1
                .iter()
                .any(|existing| existing.path == relative && existing.head == head)
            {
                return Ok(mount);
            }
            self.commit_with_tx(
                tx,
                &format!("sideline merge {relative}"),
                std::slice::from_ref(&mount),
                true,
                None,
                &[],
                false,
            )?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "sideline.merge",
                head,
                self.durability(),
            );
            if in_local {
                let forks = vec![ForkSideline {
                    id: entry.id.clone(),
                    path: entry.path.clone(),
                    local_head: Some(head),
                    packed_head: None,
                }];
                self.pack_branchline_forks(&self.line_id.to_hex(), &self.root, &forks)?;
            } else {
                let _ = self.pack_sideline(&relative)?;
            }
            self.mark_sideline_merged(&entry, in_local)?;
            self.checkout_mounts(std::slice::from_ref(&mount), false)?;
            Ok(mount)
        })
    }

    /// Persist `merged_into` on a fork sideline entry after its Mount moved.
    ///
    /// The suffix of a fork id is the original (central) sideline id. Non-fork
    /// entries are left alone.
    fn mark_sideline_merged(&self, entry: &SidelineEntry, in_local: bool) -> Result<(), CoreError> {
        let Some(base) = fork_base_sideline_id(&entry.id) else {
            return Ok(());
        };
        let dir = if in_local {
            self.root.join(branchline::BRANCHLINE_DIR)
        } else {
            self.metro_dir.clone()
        };
        let mut registry = Sidelines::read(&dir)?;
        let Some(stored) = registry.sidelines.get_mut(&entry.id) else {
            return Ok(());
        };
        stored.merged_into = Some(base.to_owned());
        registry.write(&dir)
    }

    /// Registry entries whose line is `id`. A line has at most one checkout in
    /// practice, but the registry is keyed by name and is not authoritative.
    fn branchline_entries_for(&self, id: LineId) -> Result<Vec<BranchlineEntry>, CoreError> {
        let hex = id.to_hex();
        let registry = Branchlines::read(&self.metro_dir)?;
        Ok(registry
            .branches
            .into_values()
            .filter(|entry| entry.line_id == hex)
            .collect())
    }

    /// The registered checkout path for `entry`, if it still exists.
    ///
    /// The registry `path` is display-only (see `list_branchlines`); the
    /// checkout is always derived from the central `.metro/branches/<name>`.
    fn branchline_checkout(&self, entry: &BranchlineEntry) -> Result<Option<PathBuf>, CoreError> {
        let branches_root = self.metro_dir.join("branches");
        let branch_dir = branches_root.join(&entry.name);
        if !branch_dir.is_dir() {
            return Ok(None);
        }
        let canonical_root = fs::canonicalize(&branches_root)?;
        let canonical = fs::canonicalize(&branch_dir)?;
        if canonical == canonical_root || !canonical.starts_with(&canonical_root) {
            return Err(CoreError::Config(format!(
                "branchline {} resolves outside .metro/branches; refusing to touch {}",
                entry.name,
                canonical.display()
            )));
        }
        Ok(Some(canonical))
    }

    /// Fork sidelines that belong to a branchline checkout, keyed by their
    /// composite id.
    ///
    /// Sources: the branchline sidecar registry (`.metro_branchline`), the
    /// central fork pack directory (`.metro/branchline/<id>/sideline`), and the
    /// `.metro_sideline` sidecars present in the checkout itself.
    fn fork_sidelines(
        &self,
        line_hex: &str,
        checkout: &Path,
    ) -> Result<Vec<ForkSideline>, CoreError> {
        let mut forks: BTreeMap<String, ForkSideline> = BTreeMap::new();

        let local_registry = BranchlineSidelines::read(&checkout.join(branchline::BRANCHLINE_DIR))?;
        for entry in local_registry.sidelines.values() {
            if !is_fork_sideline_id(&entry.id) {
                continue;
            }
            let local_head = fork_sideline_head(checkout, &entry.path)?
                .or_else(|| ObjectId::from_hex(&entry.head).ok())
                .filter(|head| !head.is_zero());
            forks.insert(
                entry.id.clone(),
                ForkSideline {
                    id: entry.id.clone(),
                    path: entry.path.clone(),
                    local_head,
                    packed_head: None,
                },
            );
        }

        let pack_root = self
            .metro_dir
            .join("branchline")
            .join(line_hex)
            .join("sideline");
        if pack_root.is_dir() {
            for entry in fs::read_dir(&pack_root)? {
                let entry = entry?;
                if !entry.file_type()?.is_dir() {
                    continue;
                }
                let id = entry.file_name().to_string_lossy().into_owned();
                if !is_fork_sideline_id(&id) {
                    continue;
                }
                let packed_head = read_pack_head(&entry.path().join("pack.toml"))?;
                let fork = forks.entry(id.clone()).or_insert_with(|| ForkSideline {
                    id: id.clone(),
                    path: id.clone(),
                    local_head: None,
                    packed_head: None,
                });
                fork.packed_head = packed_head;
            }
        }

        for path in sideline_sidecar_paths(checkout)? {
            let root = worktree::safe_worktree_path(checkout, &path)?;
            let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?;
            let Some(id) = nested.sideline_id() else {
                continue;
            };
            if !is_fork_sideline_id(&id) {
                continue;
            }
            let head = nested.head()?;
            let fork = forks.entry(id.clone()).or_insert_with(|| ForkSideline {
                id: id.clone(),
                path: path.clone(),
                local_head: None,
                packed_head: None,
            });
            fork.path = path;
            fork.local_head = Some(head);
        }

        Ok(forks.into_values().collect())
    }

    /// Rewrite a branchline local fork registry from its `.metro_sideline`
    /// sidecars.
    ///
    /// The registry lives at `.metro_branchline/sidelines.toml` and records
    /// `{ fork_id, path, head, central_id }` for every fork in `checkout`.
    fn write_branchline_sideline_registry(
        &self,
        checkout: &Path,
        line_hex: &str,
    ) -> Result<usize, CoreError> {
        let mut entries = BTreeMap::new();
        for path in sideline_sidecar_paths(checkout)? {
            let root = worktree::safe_worktree_path(checkout, &path)?;
            let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?;
            let Some(id) = nested.sideline_id() else {
                continue;
            };
            if !is_fork_sideline_id(&id) {
                continue;
            }
            let Some((prefix, central_id)) = id.split_once('-') else {
                continue;
            };
            if prefix != line_hex {
                return Err(CoreError::Config(format!(
                    "fork sideline {id} does not belong to branchline {line_hex}"
                )));
            }
            let central_id = central_id.to_owned();
            let head = nested.head()?.to_hex();
            entries.insert(
                id.clone(),
                BranchlineSidelineEntry {
                    id,
                    path: path.clone(),
                    head,
                    central_id,
                },
            );
        }
        let count = entries.len();
        BranchlineSidelines { sidelines: entries }.write(checkout)?;
        Ok(count)
    }

    /// Re-prefix every fork sideline id in `checkout` from `old` to `new`.
    ///
    /// Only composite `[old]-[sideline]` ids are touched; plain sidelines are
    /// left alone. The local registry is rewritten separately so its `head`
    /// and `central_id` stay consistent with the sidecars.
    fn rewrite_fork_sideline_prefix(
        &self,
        checkout: &Path,
        old: &str,
        new: &str,
    ) -> Result<usize, CoreError> {
        if old == new {
            return Ok(0);
        }
        let prefix = format!("{old}-");
        let mut rewritten = 0;
        for path in sideline_sidecar_paths(checkout)? {
            let root = worktree::safe_worktree_path(checkout, &path)?;
            let mut nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?;
            let Some(id) = nested.sideline_id() else {
                continue;
            };
            let Some(rest) = id.strip_prefix(&prefix) else {
                continue;
            };
            nested.set_sideline_id(format!("{new}-{rest}"))?;
            rewritten += 1;
        }
        Ok(rewritten)
    }

    /// Copy central fork packs from one branchline line id to another and
    /// rewrite each `pack.toml`'s `sideline_id`.
    fn copy_fork_pack_dirs(&self, old: &str, new: &str) -> Result<usize, CoreError> {
        if old == new {
            return Ok(0);
        }
        let source_root = self.metro_dir.join("branchline").join(old).join("sideline");
        if !source_root.is_dir() {
            return Ok(0);
        }
        let prefix = format!("{old}-");
        let destination_root = self.metro_dir.join("branchline").join(new).join("sideline");
        let mut copied = 0;
        for entry in fs::read_dir(&source_root)? {
            let entry = entry?;
            if !entry.file_type()?.is_dir() {
                continue;
            }
            let id = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = id.strip_prefix(&prefix) else {
                continue;
            };
            let new_id = format!("{new}-{rest}");
            let destination = destination_root.join(&new_id);
            copy_dir_all(&entry.path(), &destination)?;
            let meta_path = destination.join("pack.toml");
            if meta_path.is_file() {
                let text = fs::read_to_string(&meta_path)?;
                let mut meta: PackMeta = toml::from_str(&text)
                    .map_err(|error| CoreError::Config(format!("pack.toml: {error}")))?;
                meta.sideline_id = new_id;
                let text = toml::to_string_pretty(&meta)
                    .map_err(|error| CoreError::Config(error.to_string()))?;
                metro_vrw::write_internal_file(&meta_path, text.as_bytes())?;
            }
            copied += 1;
        }
        Ok(copied)
    }

    /// Descriptions of fork sidelines whose head is not the head of the
    /// original central sideline. Empty means everything is merged.
    fn unmerged_fork_sidelines(&self, forks: &[ForkSideline]) -> Result<Vec<String>, CoreError> {
        let registry = Sidelines::read(&self.metro_dir)?;
        let mut unmerged = Vec::new();
        for fork in forks {
            let Some((_, original)) = fork.id.split_once('-') else {
                continue;
            };
            let head = match fork.local_head.or(fork.packed_head) {
                Some(head) if !head.is_zero() => head,
                _ => continue,
            };
            let merged_head = match registry.sidelines.get(original) {
                Some(entry) => self.registered_sideline_head(entry)?,
                None => None,
            };
            match merged_head {
                Some(central) if central == head => {}
                Some(central) => unmerged.push(format!(
                    "{} at {} (head {}; central sideline {} is at {})",
                    fork.id,
                    fork.path,
                    short_hex(head),
                    original,
                    short_hex(central)
                )),
                None => unmerged.push(format!(
                    "{} at {} (head {}; central sideline {} is not registered)",
                    fork.id,
                    fork.path,
                    short_hex(head),
                    original
                )),
            }
        }
        Ok(unmerged)
    }

    fn ensure_forks_merged(
        &self,
        forks: &[ForkSideline],
        force: bool,
        action: &str,
    ) -> Result<(), CoreError> {
        let unmerged = self.unmerged_fork_sidelines(forks)?;
        if unmerged.is_empty() || force {
            return Ok(());
        }
        Err(CoreError::Config(format!(
            "branchline has unmerged fork sideline(s); {action} would lose them: {} (use --force to continue)",
            unmerged.join("; ")
        )))
    }

    /// HEAD of a registered central sideline, from its checkout or, when the
    /// checkout is gone, from its central pack.
    fn registered_sideline_head(
        &self,
        entry: &SidelineEntry,
    ) -> Result<Option<ObjectId>, CoreError> {
        let central_root = self
            .metro_dir
            .parent()
            .ok_or_else(|| CoreError::Config("metro dir has no parent directory".to_owned()))?;
        let root = worktree::safe_worktree_path(central_root, &entry.path)?;
        if root.join(sideline::SIDELINE_DIR).is_dir() {
            let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?;
            return Ok(Some(nested.head()?));
        }
        match read_pack_head(&sideline::pack_meta_path(&self.metro_dir, &entry.id))? {
            Some(head) => Ok(Some(head)),
            None => Ok(None),
        }
    }

    /// Copy every local fork sideline into the central fork pack directory
    /// (`.metro/branchline/<line>/sideline/<fork>`), like `pack_sideline`.
    fn pack_branchline_forks(
        &self,
        line_hex: &str,
        checkout: &Path,
        forks: &[ForkSideline],
    ) -> Result<usize, CoreError> {
        let mut copied = 0;
        for fork in forks {
            let Some(head) = fork.local_head else {
                continue;
            };
            if head.is_zero() {
                continue;
            }
            let root = worktree::safe_worktree_path(checkout, &fork.path)?;
            if !root.join(sideline::SIDELINE_DIR).is_dir() {
                continue;
            }
            let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?;
            let pack_root = self
                .metro_dir
                .join("branchline")
                .join(line_hex)
                .join("sideline")
                .join(&fork.id);
            let store = ObjectStore::new(&pack_root, self.config.max_object_size);
            for id in nested.store().list_object_ids()? {
                let object = nested.store().read(id)?;
                metro_vrw::object::write_object(&store, &object)?;
                copied += 1;
            }
            let meta = PackMeta {
                sideline_id: fork.id.clone(),
                line_id: nested.line_id().to_hex(),
                head: format!("{}", nested.head()?),
                generation: nested.ref_state()?.generation,
                packed_ns: now_ns(),
            };
            let text = toml::to_string_pretty(&meta)
                .map_err(|error| CoreError::Config(error.to_string()))?;
            metro_vrw::write_internal_file(&pack_root.join("pack.toml"), text.as_bytes())?;
        }
        Ok(copied)
    }

    /// Move a branchline checkout into `.metro/trash/` and drop its
    /// `.metro_branchline` so no checkout points at a line that is going away.
    fn trash_branchline_checkout(&self, name: &str, checkout: &Path) -> Result<PathBuf, CoreError> {
        let trash = self.metro_dir.join("trash");
        let stamp = now_ns();
        let mut destination = trash.join(format!("{name}-{stamp}"));
        let mut suffix = 0u32;
        while destination.exists() {
            suffix += 1;
            destination = trash.join(format!("{name}-{stamp}-{suffix}"));
        }
        metro_vrw::rename_dir(checkout, &destination)?;
        metro_vrw::remove_dir_all(&destination.join(branchline::BRANCHLINE_DIR))?;
        Ok(destination)
    }

    pub fn close_line(&self, spec: &str, force: bool) -> Result<LineMeta, CoreError> {
        let _repo = self.repo_lock()?;
        let id = self.resolve_line(spec)?;
        if id == self.central_line {
            return Err(CoreError::CentralLine);
        }
        let mut meta = match self.lines.read(id)? {
            Some(meta) => meta,
            None => return Err(CoreError::LineNotFound(spec.to_owned())),
        };
        if meta.status == line::STATUS_CLOSED {
            return Ok(meta);
        }
        let line_hex = id.to_hex();
        for entry in self.branchline_entries_for(id)? {
            let Some(checkout) = self.branchline_checkout(&entry)? else {
                continue;
            };
            let forks = self.fork_sidelines(&line_hex, &checkout)?;
            self.ensure_forks_merged(&forks, force, "close")?;
            self.pack_branchline_forks(&line_hex, &checkout, &forks)?;
        }
        meta.status = line::STATUS_CLOSED.to_owned();
        self.lines.write(&meta)?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "line.close",
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(meta)
    }

    pub fn end_line(&self, spec: &str, reason: &str, force: bool) -> Result<LineMeta, CoreError> {
        let _repo = self.repo_lock()?;
        let id = self.resolve_line(spec)?;
        if id == self.central_line {
            return Err(CoreError::CentralLine);
        }
        if id == self.line_id {
            return Err(CoreError::CurrentLine);
        }
        let meta = match self.lines.read(id)? {
            Some(meta) => meta,
            None => return Err(CoreError::LineNotFound(spec.to_owned())),
        };
        let line_hex = id.to_hex();

        // Validate and pack every checkout before deleting the line, so a
        // refusal leaves the repository untouched.
        let branchlines = self.branchline_entries_for(id)?;
        let mut checkouts = Vec::new();
        for entry in &branchlines {
            let Some(checkout) = self.branchline_checkout(entry)? else {
                continue;
            };
            let forks = self.fork_sidelines(&line_hex, &checkout)?;
            self.ensure_forks_merged(&forks, force, "end")?;
            self.pack_branchline_forks(&line_hex, &checkout, &forks)?;
            checkouts.push((entry.name.clone(), checkout));
        }
        for (name, checkout) in &checkouts {
            self.trash_branchline_checkout(name, checkout)?;
        }
        if !branchlines.is_empty() {
            let mut registry = Branchlines::read(&self.metro_dir)?;
            for entry in &branchlines {
                registry.branches.remove(&entry.name);
            }
            registry.write(&self.metro_dir)?;
        }

        let head = self.line_head(id)?;
        let mut tombstones = self.lines.read_tombstones()?;
        tombstones.lines.insert(
            id.to_hex(),
            line::Tombstone {
                head: format!("{head}"),
                ended_ns: now_ns(),
                reason: reason.to_owned(),
                name: meta.name.clone(),
            },
        );
        self.lines.write_tombstones(&tombstones)?;
        let ref_path = RefStore::new(&self.metro_dir, id).path().to_path_buf();
        match fs::remove_file(&ref_path) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.lines.remove_line_dir(id)?;
        let _ = crate::audit::record_with(&self.metro_dir, "line.end", head, self.durability());
        Ok(meta)
    }

    fn complete_pending_change(&self) -> Result<(), CoreError> {
        if let Some(target) = self.lines.read_current_next()? {
            if target == self.central_line || self.lines.read(target)?.is_some() {
                self.lines.write_current(target)?;
            }
            self.lines.remove_current_next()?;
        }
        Ok(())
    }

    fn tags_dir(&self) -> PathBuf {
        self.metro_dir.join("refs").join("tags")
    }

    /// Commit a tag points at, when `name` is a valid tag name.
    fn tag_target(&self, name: &str) -> Result<Option<ObjectId>, CoreError> {
        if line::validate_tag_name(name).is_err() {
            return Ok(None);
        }
        let path = self.tags_dir().join(name);
        Ok(RefStore::at(path).read()?.map(|reference| reference.head))
    }

    pub fn list_tags(&self) -> Result<Vec<(String, ObjectId)>, CoreError> {
        let dir = self.tags_dir();
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            if !entry.path().is_file() {
                continue;
            }
            let name = entry.file_name().to_string_lossy().into_owned();
            if let Some(reference) = RefStore::at(entry.path()).read()? {
                out.push((name, reference.head));
            }
        }
        out.sort_by(|left, right| left.0.cmp(&right.0));
        Ok(out)
    }

    pub fn create_tag(&self, name: &str, revision: Option<&str>) -> Result<ObjectId, CoreError> {
        line::validate_tag_name(name)?;
        let _repo = self.repo_lock()?;
        let target = match revision {
            Some(revision) => self.resolve_revision(revision)?,
            None => self.head()?,
        };
        if target.is_zero() {
            return Err(CoreError::InvalidRevision(
                "cannot tag an unborn line".to_owned(),
            ));
        }
        match self.store.read(target)? {
            Object::Commit(_) => {}
            other => {
                return Err(CoreError::InvalidRevision(format!(
                    "{target} is a {:?}, not a commit",
                    other.object_type()
                )))
            }
        }
        let dir = self.tags_dir();
        fs::create_dir_all(&dir)?;
        let path = dir.join(name);
        if path.exists() {
            return Err(CoreError::TagExists(name.to_owned()));
        }
        atomic_write(
            &path,
            &crate::refs::encode_ref(Ref {
                head: target,
                generation: 0,
            }),
        )?;
        let _ = crate::audit::record_with(&self.metro_dir, "tag.create", target, self.durability());
        Ok(target)
    }

    pub fn delete_tag(&self, name: &str) -> Result<(), CoreError> {
        line::validate_tag_name(name)?;
        let _repo = self.repo_lock()?;
        let path = self.tags_dir().join(name);
        match fs::remove_file(&path) {
            Ok(()) => {
                let _ = crate::audit::record_with(
                    &self.metro_dir,
                    "tag.delete",
                    ObjectId::ZERO,
                    self.durability(),
                );
                Ok(())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                Err(CoreError::TagNotFound(name.to_owned()))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn index_path(&self) -> PathBuf {
        self.line_dir().join("index")
    }

    pub fn index_next_path(&self) -> PathBuf {
        self.line_dir().join("index.next")
    }

    fn repo_path(&self, path: &Path) -> Result<RepoPath, CoreError> {
        let relative = path
            .strip_prefix(&self.metro_dir)
            .map_err(|_| CoreError::InvalidPath(format!("{} is outside .metro", path.display())))?;
        let relative = relative.to_string_lossy().replace('\\', "/");
        Ok(RepoPath::parse(&relative)?)
    }

    fn write_index_file_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        index: &Index,
        path: &Path,
    ) -> Result<(), CoreError> {
        let repo_path = self.repo_path(path)?;
        let bytes = index.encode()?;
        tx.write_repo_file(&repo_path, &bytes)?;
        Ok(())
    }

    fn rename_index_file_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        from: &Path,
        to: &Path,
    ) -> Result<(), CoreError> {
        let from = self.repo_path(from)?;
        let to = self.repo_path(to)?;
        tx.rename_repo_file(&from, &to)?;
        Ok(())
    }

    /// V2: ref writes go through VRW while core still owns the lock.
    fn write_ref_record_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        store: &RefStore,
        next: Ref,
    ) -> Result<(), CoreError> {
        let repo_path = self.repo_path(store.path())?;
        let bytes = crate::refs::encode_ref(next);
        tx.write_repo_file(&repo_path, &bytes)?;
        Ok(())
    }

    fn write_ref_update_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        store: &RefStore,
        expected_generation: u64,
        head: metro_domain::CommitId,
    ) -> Result<Ref, CoreError> {
        let next = store.prepare_update(expected_generation, head)?;
        self.write_ref_record_tx(tx, store, next)?;
        Ok(next)
    }

    pub fn ref_state(&self) -> Result<Ref, CoreError> {
        match self.refs.read()? {
            Some(reference) => Ok(reference),
            None => Err(CoreError::CorruptRef("ref file is missing".to_owned())),
        }
    }

    pub fn head(&self) -> Result<ObjectId, CoreError> {
        Ok(self.ref_state()?.head)
    }

    /// Lenient ref/index snapshot for `status` (M-19).
    ///
    /// A persistent mismatch is returned with `base_mismatch = true` so status
    /// can show it, rather than failing the whole read.
    pub fn status_state(&self) -> Result<(Ref, Index, bool), CoreError> {
        for _ in 0..4 {
            let before = self.ref_state()?;
            let index = self.read_index()?;
            let after = self.ref_state()?;
            if before == after
                && index.head == after.head
                && index.index_generation == after.generation
            {
                return Ok((after, index, false));
            }
            std::thread::yield_now();
        }
        let _lock = self.lock()?;
        let ref_state = self.ref_state()?;
        let index = self.read_index()?;
        let mismatch =
            index.head != ref_state.head || index.index_generation != ref_state.generation;
        Ok((ref_state, index, mismatch))
    }
    /// A ref/index pair that belong to the same generation (M-19).
    ///
    /// Readers take no lock. A commit writes `ref` and `index` in sequence, so
    /// reading them separately can observe a transient mix. Re-read until both
    /// agree and the ref did not move; if that keeps failing, take the line
    /// lock for one stable read.
    pub fn consistent_state(&self) -> Result<(Ref, Index), CoreError> {
        for _ in 0..4 {
            let before = self.ref_state()?;
            let index = self.read_index()?;
            let after = self.ref_state()?;
            if before == after
                && index.head == after.head
                && index.index_generation == after.generation
            {
                return Ok((after, index));
            }
            std::thread::yield_now();
        }
        let _lock = self.lock()?;
        let ref_state = self.ref_state()?;
        let index = self.read_index()?;
        if index.head == ref_state.head && index.index_generation == ref_state.generation {
            Ok((ref_state, index))
        } else {
            Err(CoreError::Config(
                "index is not synchronized with the ref; run `metro index rebase` or `metro fsck --rebuild-index`"
                    .to_owned(),
            ))
        }
    }

    pub fn read_index(&self) -> Result<Index, CoreError> {
        let index = Index::read(&self.index_path(), self.line_id)?;
        self.check_index_limits(&index)?;
        Ok(index)
    }

    fn check_index_limits(&self, index: &Index) -> Result<(), CoreError> {
        for entry in index.entries() {
            if entry.path.len() > self.config.max_path_bytes {
                return Err(CoreError::CorruptIndex(format!(
                    "path too long: {} bytes (max_path_bytes = {})",
                    entry.path.len(),
                    self.config.max_path_bytes
                )));
            }
        }
        Ok(())
    }

    pub fn head_commit(&self) -> Result<Option<Commit>, CoreError> {
        let head = self.head()?;
        if head.is_zero() {
            return Ok(None);
        }
        Ok(Some(self.read_commit(head)?))
    }

    pub fn read_object(&self, id: ObjectId) -> Result<Object, CoreError> {
        Ok(self.store.read(id)?)
    }

    /// Ingest a remotely received object. Returns `true` when it was written.
    /// The object id and encoding are verified independently of the sender.
    pub fn ingest_object(&self, id: ObjectId, bytes: &[u8]) -> Result<bool, CoreError> {
        if self.store.exists(id) {
            return Ok(false);
        }
        let actual = metro_format::object_id(bytes);
        if actual != id {
            return Err(CoreError::CorruptRef(format!(
                "remote object id mismatch: announced {id}, computed {actual}"
            )));
        }
        let object = metro_format::decode_object(bytes, self.store.max_object_size())
            .map_err(|error| CoreError::Config(format!("remote object {id}: {error}")))?;
        self.with_repo_tx(|tx| {
            let written = tx.write_object(&object)?;
            if written != id {
                return Err(CoreError::CorruptRef(format!(
                    "remote object {id} re-encoded as {written}"
                )));
            }
            Ok(())
        })?;
        Ok(true)
    }

    /// Set the current line's ref (used by clone after fetch).
    pub fn write_current_head(&self, head: ObjectId, generation: u64) -> Result<(), CoreError> {
        if head.is_zero() != (generation == 0) {
            return Err(CoreError::CorruptRef(
                "head and generation disagree".to_owned(),
            ));
        }
        let store = self.refs();
        let next = Ref { head, generation };
        let repo_path = self.repo_path(store.path())?;
        let bytes = crate::refs::encode_ref(next);
        self.vrw.transaction(Scope::Repo, Actor::Core, |tx| {
            tx.write_repo_file(&repo_path, &bytes)
        })?;
        Ok(())
    }

    /// Remote-tracking ref for `remote` / `line`.
    pub fn write_tracking_ref(
        &self,
        remote: &str,
        line: &str,
        head: ObjectId,
    ) -> Result<(), CoreError> {
        crate::remote::write_tracking_ref(self, remote, line, head)
    }

    pub fn blob_bytes(&self, id: ObjectId) -> Result<Vec<u8>, CoreError> {
        profile::counters::inc(profile::counters::BLOB_READS);
        match self.store.read(id)? {
            Object::Blob(blob) => Ok(blob.into_bytes()),
            Object::ChunkList(list) => crate::chunk::assemble(&self.store, &list),
            other => Err(CoreError::CorruptRef(format!(
                "expected blob or chunk list, got {:?}: {id}",
                other.object_type()
            ))),
        }
    }

    /// Strict blob read (M-14): a chunk list or other type is an error.
    pub fn read_blob_id(&self, id: BlobId) -> Result<Vec<u8>, CoreError> {
        profile::counters::inc(profile::counters::BLOB_READS);
        match self.store.read(id.as_object())? {
            Object::Blob(blob) => Ok(blob.into_bytes()),
            other => Err(CoreError::CorruptRef(format!(
                "expected blob, got {:?}: {id}",
                other.object_type()
            ))),
        }
    }

    /// Strict chunk-list read (M-14).
    pub fn read_chunk_list_id(&self, id: ChunkListId) -> Result<ChunkList, CoreError> {
        match self.store.read(id.as_object())? {
            Object::ChunkList(list) => Ok(list),
            other => Err(CoreError::CorruptRef(format!(
                "expected chunk list, got {:?}: {id}",
                other.object_type()
            ))),
        }
    }

    /// Read the working tree as raw bytes, rejecting symlinks and reparse points.
    pub fn worktree_bytes(&self) -> Result<BTreeMap<String, Vec<u8>>, CoreError> {
        worktree::read_all_files(&self.root)
    }

    /// Per-path state of the working tree for `diff`.
    ///
    /// The value is `Some(blob_id)` when the index stat cache proves the file
    /// still has the indexed content, and `None` when the caller must read the
    /// file. Paths absent from the map are tracked files missing from the
    /// worktree (deletions). Untracked files appear with `None`.
    pub fn worktree_diff_state(&self) -> Result<BTreeMap<String, Option<ObjectId>>, CoreError> {
        let index = self.read_index()?;
        let worktree::WorktreeScan {
            files: mut scanned_files,
            ignore,
        } = worktree::scan_worktree(&self.root)?;
        let index_paths: BTreeSet<String> = index
            .entries()
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        worktree::adopt_index_case(&mut scanned_files, &index_paths);
        let mut state = BTreeMap::new();
        let mut files = scanned_files.into_iter().peekable();
        for entry in index.entries() {
            while let Some((path, _)) = files.peek() {
                if path.as_str() >= entry.path.as_str() {
                    break;
                }
                let (path, _) = files.next().expect("peeked");
                state.insert(path, None);
            }
            match files.peek() {
                Some((path, _)) if path == &entry.path => {
                    let (_, file) = files.next().expect("peeked");
                    // Same trust rule as `status`: mode must match, and an
                    // unchanged size/mtime/ctime is enough unless the index
                    // itself is as new as the file.
                    let clean = file.is_file
                        && file.mode == entry.mode
                        && worktree_file_matches_entry(entry, &file, index.written_at_ns);
                    if clean {
                        state.insert(entry.path.clone(), Some(entry.blob_id));
                    } else {
                        state.insert(entry.path.clone(), None);
                    }
                }
                // Tracked but missing: a deletion (absent from the map).
                _ => {}
            }
        }
        for (path, worktree_file) in files {
            if !worktree_file.is_symlink && !ignore.is_ignored(&path, false) {
                state.insert(path, None);
            }
        }
        Ok(state)
    }

    /// Read one worktree file for `diff`, rejecting symlinks/reparse points.
    pub fn worktree_file_bytes(&self, path: &str) -> Result<Vec<u8>, CoreError> {
        let relative = worktree::normalize_relative(path)?;
        let full = worktree::safe_worktree_path(&self.root, &relative)?;
        let metadata = fs::symlink_metadata(&full)?;
        if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
            return Err(CoreError::SymlinkUnsupported(relative));
        }
        Ok(fs::read(full)?)
    }

    fn hash_worktree_file(&self, path: &Path) -> Result<ObjectId, CoreError> {
        let metadata = fs::symlink_metadata(path)?;
        let size = metadata.len();
        if size > u64::from(self.store.max_object_size()) {
            return Err(CoreError::Storage(
                metro_storage::StorageError::PayloadTooLarge {
                    len: size as usize,
                    max: self.store.max_object_size() as usize,
                },
            ));
        }
        let payload_len = u32::try_from(size).map_err(|_| {
            CoreError::Storage(metro_storage::StorageError::PayloadTooLarge {
                len: size as usize,
                max: u32::MAX as usize,
            })
        })?;
        let mut file = fs::File::open(path)?;
        Ok(metro_format::hash_blob_stream(&mut file, payload_len)?)
    }

    fn hash_worktree_entry(&self, path: &Path, chunked: bool) -> Result<ObjectId, CoreError> {
        profile::counters::inc(profile::counters::WORKTREE_HASHES);
        if !chunked {
            return self.hash_worktree_file(path);
        }
        let metadata = fs::metadata(path)?;
        if metadata.len() > u64::from(self.store.max_object_size()) {
            return Err(CoreError::Storage(
                metro_storage::StorageError::PayloadTooLarge {
                    len: metadata.len() as usize,
                    max: self.store.max_object_size() as usize,
                },
            ));
        }
        let bytes = fs::read(path)?;
        crate::chunk::hash_chunked(&bytes)
    }

    // ---------------------------------------------------------------- staging

    pub fn stage_file(&self, relative_path: &str) -> Result<IndexEntry, CoreError> {
        let relative = worktree::normalize_relative(relative_path)?;
        self.with_line_tx(|tx| {
            self.ensure_line_open()?;
            self.recover_locked(tx)?;
            let mut index = self.read_index()?;
            worktree::drop_case_variants(&mut index, std::slice::from_ref(&relative));
            let entry = self.stage_into_index(tx, &mut index, &relative)?;
            tx.flush_pending()?;
            self.write_index_tx(tx, &index)?;
            Ok(entry)
        })
    }

    /// Stage files, or directories recursively. Returns the number of staged
    /// paths. Missing paths are an error (use `add_all_tracked` for deletions).
    pub fn add_paths(&self, paths: &[String]) -> Result<usize, CoreError> {
        self.add_paths_with_force(paths, false)
    }

    /// Stage paths, optionally including files excluded by `.gitignore` /
    /// `.metroignore`. `.git` and `.metro` are never staged.
    pub fn add_paths_with_force(&self, paths: &[String], force: bool) -> Result<usize, CoreError> {
        Ok(self.add_paths_with_report(paths, force)?.staged)
    }

    /// Stage paths and report symlinks skipped during directory expansion.
    pub fn add_paths_with_report(
        &self,
        paths: &[String],
        force: bool,
    ) -> Result<AddReport, CoreError> {
        self.with_line_tx(|tx| {
            self.ensure_line_open()?;
            self.recover_locked(tx)?;
            let mut index = self.read_index()?;
            let tracked: BTreeSet<String> = index
                .entries()
                .iter()
                .map(|entry| entry.path.clone())
                .collect();
            let mut files = BTreeSet::new();
            let mut skipped_symlinks = Vec::new();
            let mut case_resolver =
                worktree::case_insensitive_paths().then(|| worktree::CaseResolver::new(&self.root));
            for path in paths {
                let relative = worktree::normalize_relative(path)?;
                let relative = match case_resolver.as_mut() {
                    Some(resolver) => resolver.resolve(&relative)?.unwrap_or(relative),
                    None => relative,
                };
                let full = worktree::safe_worktree_path(&self.root, &relative)?;
                let metadata = match fs::symlink_metadata(&full) {
                    Ok(metadata) => metadata,
                    Err(error) if worktree::is_missing(&error) => {
                        return Err(CoreError::PathNotFound(relative))
                    }
                    Err(error) => return Err(error.into()),
                };
                if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
                    return Err(CoreError::SymlinkUnsupported(relative));
                }
                if metadata.is_dir() {
                    if !force && worktree::is_dir_ignored(&self.root, &relative, &tracked)? {
                        return Err(CoreError::IgnoredPath(relative));
                    }
                    let scan =
                        worktree::list_files_for_add(&self.root, &relative, &tracked, force)?;
                    files.extend(scan.files);
                    skipped_symlinks.extend(scan.skipped_symlinks);
                } else if metadata.is_file() {
                    if !force
                        && !tracked.contains(&relative)
                        && worktree::is_path_ignored(&self.root, &relative, false)?
                    {
                        return Err(CoreError::IgnoredPath(relative));
                    }
                    files.insert(relative);
                } else {
                    return Err(CoreError::InvalidPath(relative));
                }
            }
            let files: Vec<String> = files.into_iter().collect();
            let count = self.stage_files(tx, &mut index, &files)?;
            tx.flush_pending()?;
            self.write_index_tx(tx, &index)?;
            Ok(AddReport {
                staged: count,
                skipped_symlinks,
            })
        })
    }

    /// Stage modifications to tracked files and stage deletions of tracked
    /// files that no longer exist. Untracked files are never added.
    pub fn add_all_tracked(&self) -> Result<usize, CoreError> {
        self.with_line_tx(|tx| self.add_all_tracked_tx(tx))
    }

    fn add_all_tracked_tx(&self, tx: &metro_vrw::Tx<'_>) -> Result<usize, CoreError> {
        self.ensure_line_open()?;
        self.recover_locked(tx)?;
        let mut index = self.read_index()?;
        let view = self.active_view()?;
        let paths: Vec<String> = index.entries().iter().map(|e| e.path.clone()).collect();
        let mut to_stage = Vec::new();
        let mut count = 0;
        let mut case_resolver =
            worktree::case_insensitive_paths().then(|| worktree::CaseResolver::new(&self.root));
        for path in paths {
            if let Some(view) = &view {
                if !view.matches(&path) {
                    // Not materialized in this view: never stage an implicit
                    // deletion just because the file is absent.
                    continue;
                }
            }
            if let Some(resolver) = case_resolver.as_mut() {
                if let Some(actual) = resolver.resolve(&path)? {
                    if actual != path {
                        // Case-only rename on a case-insensitive filesystem:
                        // replace the index spelling with the on-disk one.
                        index.remove(&path);
                        count += 1;
                        to_stage.push(actual);
                        continue;
                    }
                }
            }
            let full = worktree::safe_worktree_path(&self.root, &path)?;
            match fs::symlink_metadata(&full) {
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || worktree::is_reparse_point(&metadata) =>
                {
                    return Err(CoreError::SymlinkUnsupported(path));
                }
                Ok(metadata) if metadata.is_file() => to_stage.push(path),
                Ok(metadata) if metadata.is_dir() => {
                    // A tracked file was replaced by a directory; stage the
                    // deletion, then the caller can add the new directory.
                    index.remove(&path);
                    count += 1;
                }
                Ok(_) => return Err(CoreError::InvalidPath(path)),
                Err(error) if worktree::is_missing(&error) => {
                    index.remove(&path);
                    count += 1;
                }
                Err(error) => return Err(error.into()),
            }
        }
        count += self.stage_files(tx, &mut index, &to_stage)?;
        tx.flush_pending()?;
        self.write_index_tx(tx, &index)?;
        Ok(count)
    }

    fn worker_count(&self) -> usize {
        if let Some(workers) = self.workers {
            return workers;
        }
        if let Ok(value) = std::env::var("METRO_WORKERS") {
            if let Ok(workers) = value.parse::<usize>() {
                if (1..=64).contains(&workers) {
                    return workers;
                }
            }
        }
        // I/O-bound default: oversubscribe the CPU count a little, capped at 16.
        std::thread::available_parallelism()
            .map(|parallelism| (parallelism.get() * 2).min(16))
            .unwrap_or(1)
            .max(1)
    }

    /// Stage independent files. Reads, hashes, compresses and writes objects in
    /// parallel when `METRO_WORKERS` > 1; index updates stay single-threaded.
    fn stage_files(
        &self,
        tx: &metro_vrw::Tx<'_>,
        index: &mut Index,
        files: &[String],
    ) -> Result<usize, CoreError> {
        if files.is_empty() {
            return Ok(0);
        }
        // On a case-insensitive filesystem a case-only rename is still the
        // same path. Drop the old spelling before merging the new one.
        worktree::drop_case_variants(index, files);
        let workers = self.worker_count().min(files.len());
        let snapshot: BTreeMap<String, IndexEntry> = index
            .entries()
            .iter()
            .map(|entry| (entry.path.clone(), entry.clone()))
            .collect();
        let written_at = index.written_at_ns;

        if workers <= 1 || files.len() < 64 {
            let mut collected = Vec::with_capacity(files.len());
            for path in files {
                collected.push(self.stage_entry(tx, path, snapshot.get(path), written_at)?);
            }
            tx.flush_pending()?;
            index.merge_staged(collected)?;
            return Ok(files.len());
        }

        let chunk_size = files.len().div_ceil(workers).max(1);
        let mut collected: Vec<IndexEntry> = Vec::with_capacity(files.len());
        let mut error: Option<CoreError> = None;
        let tx_ref = tx;
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for slice in files.chunks(chunk_size) {
                let snapshot = &snapshot;
                handles.push(scope.spawn(move || -> Result<Vec<IndexEntry>, CoreError> {
                    let mut out = Vec::with_capacity(slice.len());
                    for path in slice {
                        out.push(self.stage_entry(tx_ref, path, snapshot.get(path), written_at)?);
                    }
                    Ok(out)
                }));
            }
            for handle in handles {
                match handle.join() {
                    Ok(Ok(entries)) => collected.extend(entries),
                    Ok(Err(found)) => {
                        if error.is_none() {
                            error = Some(found);
                        }
                    }
                    Err(_) => {
                        if error.is_none() {
                            error =
                                Some(CoreError::Config("add worker thread panicked".to_owned()));
                        }
                    }
                }
            }
        });
        if let Some(found) = error {
            return Err(found);
        }
        tx.flush_pending()?;
        index.merge_staged(collected)?;
        Ok(files.len())
    }

    fn stage_into_index(
        &self,
        tx: &metro_vrw::Tx<'_>,
        index: &mut Index,
        relative: &str,
    ) -> Result<IndexEntry, CoreError> {
        let existing = index
            .entries()
            .iter()
            .find(|entry| entry.path == relative)
            .cloned();
        let entry = self.stage_entry(tx, relative, existing.as_ref(), index.written_at_ns)?;
        index.upsert(entry.clone());
        Ok(entry)
    }

    fn stage_entry(
        &self,
        writer: &metro_vrw::Tx<'_>,
        relative: &str,
        existing: Option<&IndexEntry>,
        index_written_at: i64,
    ) -> Result<IndexEntry, CoreError> {
        validate_index_path(relative)?;
        if relative.len() > self.config.max_path_bytes {
            return Err(CoreError::InvalidPath(relative.to_owned()));
        }
        let full = worktree::safe_worktree_path(&self.root, relative)?;
        let metadata = fs::symlink_metadata(&full)?;
        if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
            return Err(CoreError::SymlinkUnsupported(relative.to_owned()));
        }
        if !metadata.is_file() {
            return Err(CoreError::InvalidPath(relative.to_owned()));
        }
        if metadata.len() > u64::from(self.store.max_object_size()) {
            return Err(CoreError::Storage(
                metro_storage::StorageError::PayloadTooLarge {
                    len: metadata.len() as usize,
                    max: self.store.max_object_size() as usize,
                },
            ));
        }
        if let Some(existing) = existing {
            if metadata_matches_entry(existing, &metadata, index_written_at)
                && file_mode(&metadata) == existing.mode
            {
                return Ok(existing.clone());
            }
        }
        let read_start = profile::stamp();
        let contents = fs::read(&full)?;
        profile::since(profile::ADD_READ, read_start);
        let (blob_id, flags) = if contents.len() as u64 >= self.config.chunk_threshold_bytes {
            (crate::chunk::chunk_and_store(writer, &contents)?, 1)
        } else {
            (
                writer.write_object_deferred(&Object::Blob(Blob::new(contents)))?,
                0,
            )
        };
        IndexEntry::new(
            relative,
            file_mode(&metadata),
            blob_id,
            metadata.len(),
            metadata.modified().map(system_time_ns).unwrap_or(0),
            metadata.created().map(system_time_ns).unwrap_or(0),
            [0; 24],
            flags,
        )
    }

    pub(crate) fn write_index_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        index: &Index,
    ) -> Result<(), CoreError> {
        // Keep `head` / `index_generation` as the base the entries were staged
        // against. Overwriting them with the *current* ref head hides drift
        // after an external push (M-15 / M-17).
        let mut next = index.clone();
        next.written_at_ns = now_ns();
        self.write_index_file_tx(tx, &next, &self.index_path())?;
        Ok(())
    }

    /// Locked base index for a caller that will modify it in memory.
    ///
    /// Runs recovery and verifies the index base, but does not write anything.
    pub(crate) fn open_index_tx(&self, tx: &metro_vrw::Tx<'_>) -> Result<Index, CoreError> {
        self.ensure_line_open()?;
        self.recover_locked(tx)?;
        let index = self.read_index()?;
        let ref_state = self.ref_state()?;
        if index.head != ref_state.head || index.index_generation != ref_state.generation {
            return Err(CoreError::RebaseRequired(rebase_message(
                Some(index.head),
                ref_state.head,
            )));
        }
        Ok(index)
    }

    /// Stage `add` paths and drop `remove` paths in an in-memory index.
    ///
    /// Blobs are written through `tx`; the index file is left untouched. The
    /// caller either commits the index (`commit_index_with_tx`) or writes it
    /// with `write_index_tx`, so a failed commit leaves no staged changes.
    pub(crate) fn stage_paths_into_index_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        index: &mut Index,
        add: &[String],
        remove: &[String],
    ) -> Result<(), CoreError> {
        for path in remove {
            let relative = worktree::normalize_relative(path)?;
            index.remove(&relative);
        }
        for path in add {
            let relative = worktree::normalize_relative(path)?;
            self.stage_into_index(tx, index, &relative)?;
        }
        Ok(())
    }

    /// Refuse mutations while a crashed addon apply is unresolved (M-25).
    fn ensure_apply_ready(&self) -> Result<(), CoreError> {
        match crate::addon_apply::incomplete_apply(&self.metro_dir, self.line_id)? {
            Some(txid) => Err(CoreError::ApplyIncomplete(txid)),
            None => Ok(()),
        }
    }

    /// Run `f` in a line-locked VRW transaction at the current line.
    pub(crate) fn with_line_tx<T>(
        &self,
        f: impl FnOnce(&metro_vrw::Tx<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let mut outcome = None;
        self.vrw
            .transaction(Scope::Line(self.line_id), Actor::Core, |tx| {
                outcome = Some((|| {
                    self.ensure_apply_ready()?;
                    f(tx)
                })());
                Ok(())
            })?;
        outcome.unwrap_or_else(|| {
            Err(CoreError::Config(
                "transaction ended without a result".to_owned(),
            ))
        })
    }

    /// Run `f` in a repo-locked VRW transaction.
    fn with_repo_tx<T>(
        &self,
        f: impl FnOnce(&metro_vrw::Tx<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let mut outcome = None;
        self.vrw.transaction(Scope::Repo, Actor::Core, |tx| {
            outcome = Some(f(tx));
            Ok(())
        })?;
        outcome.unwrap_or_else(|| {
            Err(CoreError::Config(
                "transaction ended without a result".to_owned(),
            ))
        })
    }

    /// Run `f` in a line-locked VRW transaction that also holds the repo lock.
    ///
    /// VRW always acquires the repo lock first, then the line lock, so this
    /// matches the order used by `gc` and `lock_all_lines`.
    fn with_repo_line_tx<T>(
        &self,
        f: impl FnOnce(&metro_vrw::Tx<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        self.with_repo_line_tx_for(self.line_id, f)
    }

    /// Same as `with_repo_line_tx` for an explicitly selected line.
    ///
    /// `remote::serve` receives a line name per request, which need not be the
    /// line this `Repository` was opened with.
    pub(crate) fn with_repo_line_tx_for<T>(
        &self,
        line_id: LineId,
        f: impl FnOnce(&metro_vrw::Tx<'_>) -> Result<T, CoreError>,
    ) -> Result<T, CoreError> {
        let mut outcome = None;
        self.vrw.transaction_repo_line(line_id, Actor::Core, |tx| {
            outcome = Some(
                (|| match crate::addon_apply::incomplete_apply(&self.metro_dir, line_id)? {
                    Some(txid) => Err(CoreError::ApplyIncomplete(txid)),
                    None => f(tx),
                })(),
            );
            Ok(())
        })?;
        outcome.unwrap_or_else(|| {
            Err(CoreError::Config(
                "transaction ended without a result".to_owned(),
            ))
        })
    }

    // ---------------------------------------------------------------- status

    pub fn status(&self) -> Result<Status, CoreError> {
        let index_start = profile::stamp();
        let (ref_state, index, base_mismatch) = self.status_state()?;
        let head = ref_state.head;
        profile::since(profile::STATUS_INDEX, index_start);
        let walk_start = profile::stamp();
        let scan = worktree::scan_worktree(&self.root)?;
        profile::since(profile::STATUS_WALK, walk_start);
        let worktree::WorktreeScan {
            files: mut scanned_files,
            ignore,
        } = scan;
        let index_paths: BTreeSet<String> = index
            .entries()
            .iter()
            .map(|entry| entry.path.clone())
            .collect();
        worktree::adopt_index_case(&mut scanned_files, &index_paths);
        let head_start = profile::stamp();
        let (head_entries, mounts) = self.tree_entries_and_mounts_at(head)?;
        profile::since(profile::STATUS_HEAD, head_start);

        let staged_start = profile::stamp();
        let mut staged = Vec::new();
        let mut head_iter = head_entries.iter().peekable();
        // Merge the sorted head entries with the sorted index (no maps).
        for entry in index.entries() {
            while let Some(head) = head_iter.peek() {
                if head.path.as_str() >= entry.path.as_str() {
                    break;
                }
                let head = head_iter.next().expect("peeked");
                staged.push(StatusEntry {
                    path: head.path.clone(),
                    kind: ChangeKind::Deleted,
                });
            }
            match head_iter.peek() {
                Some(head) if head.path == entry.path => {
                    let head = head_iter.next().expect("peeked");
                    if head.blob_id != entry.blob_id || head.mode != entry.mode {
                        staged.push(StatusEntry {
                            path: entry.path.clone(),
                            kind: ChangeKind::Modified,
                        });
                    }
                }
                _ => staged.push(StatusEntry {
                    path: entry.path.clone(),
                    kind: ChangeKind::Added,
                }),
            }
        }
        for head in head_iter {
            staged.push(StatusEntry {
                path: head.path.clone(),
                kind: ChangeKind::Deleted,
            });
        }
        profile::since(profile::STATUS_STAGED, staged_start);

        // One merge over the sorted index entries and the sorted walk: index
        // entries get the metadata the walk already collected (no second stat),
        // and walked paths missing from the index become untracked candidates.
        let stat_start = profile::stamp();
        let mut unstaged = Vec::new();
        let mut untracked = Vec::new();
        let mut files = scanned_files.into_iter().peekable();
        for entry in index.entries() {
            while let Some((path, _)) = files.peek() {
                if path.as_str() >= entry.path.as_str() {
                    break;
                }
                let (path, worktree_file) = files.next().expect("peeked");
                if !worktree_file.is_symlink && !path_under_mount(&path, &mounts) {
                    untracked.push(path);
                }
            }
            let file = match files.peek() {
                Some((path, _)) if path == &entry.path => files.next().map(|(_, file)| file),
                _ => None,
            };
            match file {
                Some(file) if file.is_file => {
                    if file.mode != entry.mode {
                        unstaged.push(StatusEntry {
                            path: entry.path.clone(),
                            kind: ChangeKind::Modified,
                        });
                        continue;
                    }
                    // Stat cache: an unchanged size/mtime/ctime is trusted
                    // unless the timestamp is as new as the index itself.
                    if worktree_file_matches_entry(entry, &file, index.written_at_ns) {
                        continue;
                    }
                    let full = self.root.join(&entry.path);
                    if self.hash_worktree_entry(&full, entry.is_chunked())? != entry.blob_id {
                        unstaged.push(StatusEntry {
                            path: entry.path.clone(),
                            kind: ChangeKind::Modified,
                        });
                    }
                }
                Some(_) => unstaged.push(StatusEntry {
                    path: entry.path.clone(),
                    kind: ChangeKind::Modified,
                }),
                None => unstaged.push(StatusEntry {
                    path: entry.path.clone(),
                    kind: ChangeKind::Deleted,
                }),
            }
        }
        for (path, worktree_file) in files {
            if !worktree_file.is_symlink && !path_under_mount(&path, &mounts) {
                untracked.push(path);
            }
        }
        profile::since(profile::STATUS_STAT, stat_start);

        // Ignored untracked files are not reported. Tracked files stay visible
        // even when a later `.gitignore` / `.metroignore` matches them.
        untracked.retain(|path| !ignore.is_ignored(path, false));

        // Sparse view: tracked files outside the view are not materialized, so
        // their absence is not a deletion. Staged changes stay index-wide.
        if let Some(view) = self.active_view()? {
            unstaged.retain(|entry| view.matches(&entry.path));
            untracked.retain(|path| view.matches(path));
        }

        Ok(Status {
            head,
            staged,
            unstaged,
            untracked,
            mounts,
            base_mismatch,
            base_head: index.head,
        })
    }

    // ---------------------------------------------------------------- commit

    pub fn commit(&self, message: &str) -> Result<ObjectId, CoreError> {
        self.commit_internal(message, &[], false, None, &[], false)
    }

    /// Create a signed commit (commit v2) with a raw Ed25519 secret key.
    pub fn commit_signed(&self, message: &str, secret: &[u8; 32]) -> Result<ObjectId, CoreError> {
        self.commit_internal(message, &[], false, Some(secret), &[], false)
    }

    /// Replace HEAD with a new commit carrying HEAD's parents, the current
    /// index as its tree and `message`. The ref generation advances (CAS) and
    /// the index is rebased onto the amended commit.
    pub fn commit_amend(
        &self,
        message: &str,
        signer: Option<&[u8; 32]>,
    ) -> Result<ObjectId, CoreError> {
        self.commit_internal(message, &[], false, signer, &[], true)
    }

    // ----------------------------------------------------------------- view

    pub fn view_store(&self) -> crate::view::ViewStore {
        crate::view::ViewStore::new(&self.metro_dir)
    }

    pub fn list_views(&self) -> Result<Vec<String>, CoreError> {
        self.view_store().list()
    }

    pub fn read_view(&self, name: &str) -> Result<crate::view::View, CoreError> {
        self.view_store().read(name)
    }

    /// Create or replace a view definition. This never touches the worktree.
    pub fn save_view(&self, name: &str, paths: &[String]) -> Result<crate::view::View, CoreError> {
        let view = crate::view::View::new(name, paths)?;
        let _repo = self.repo_lock()?;
        self.view_store().write(&view)?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "view.save",
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(view)
    }

    pub fn remove_view(&self, name: &str) -> Result<(), CoreError> {
        let _repo = self.repo_lock()?;
        self.view_store().remove(name)?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "view.remove",
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(())
    }

    /// Active view definition, if one is set.
    pub fn active_view(&self) -> Result<Option<crate::view::View>, CoreError> {
        self.view_store().active_view()
    }

    /// Switch to `name`, materializing its missing paths. Existing files are
    /// never overwritten or deleted; HEAD, index and history are unchanged.
    pub fn apply_view(&self, name: &str) -> Result<usize, CoreError> {
        self.with_repo_line_tx(|tx| {
            self.recover_locked(tx)?;
            if self.merge_state()?.is_some() {
                return Err(CoreError::Config(
                    "merge in progress; finish or abort it before changing the view".to_owned(),
                ));
            }
            let store = self.view_store();
            let target = store.read(name)?;
            // Force a read of the old active view so a corrupt definition fails
            // before any worktree change.
            let _ = self.active_view()?;
            let written = self.materialize_missing(Some(&target))?;
            store.set_active(name)?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "view.apply",
                ObjectId::ZERO,
                self.durability(),
            );
            Ok(written)
        })
    }

    /// Remove the active view (full worktree again), materializing missing
    /// tracked files. Existing files are never deleted.
    pub fn clear_view(&self) -> Result<usize, CoreError> {
        self.with_repo_line_tx(|tx| {
            self.recover_locked(tx)?;
            if self.merge_state()?.is_some() {
                return Err(CoreError::Config(
                    "merge in progress; finish or abort it before changing the view".to_owned(),
                ));
            }
            let _ = self.active_view()?;
            let written = self.materialize_missing(None)?;
            self.view_store().clear_active()?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "view.clear",
                ObjectId::ZERO,
                self.durability(),
            );
            Ok(written)
        })
    }

    fn materialize_missing(&self, view: Option<&crate::view::View>) -> Result<usize, CoreError> {
        let index = self.read_index()?;
        let mut touched: BTreeSet<PathBuf> = BTreeSet::new();
        let mut written = 0;
        for entry in index.entries() {
            if let Some(view) = view {
                if !view.matches(&entry.path) {
                    continue;
                }
            }
            let full = worktree::safe_worktree_path(&self.root, &entry.path)?;
            match fs::symlink_metadata(&full) {
                Ok(metadata) => {
                    if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
                        return Err(CoreError::SymlinkUnsupported(entry.path.clone()));
                    }
                    // Never overwrite an existing (possibly user-edited) file.
                    continue;
                }
                Err(error) if worktree::is_missing(&error) => {}
                Err(error) => return Err(error.into()),
            }
            self.write_checkout_entry(entry, &full, &mut touched)?;
            written += 1;
        }
        for dir in touched {
            if dir.is_dir() {
                metro_vrw::fsync_directory_with(&dir, self.durability())?;
            }
        }
        Ok(written)
    }

    fn merge_state_path(&self) -> PathBuf {
        self.metro_dir.join("merge.toml")
    }

    /// Pending merge state, if a merge stopped with conflicts.
    pub fn merge_state(&self) -> Result<Option<MergeState>, CoreError> {
        let path = self.merge_state_path();
        match fs::read_to_string(&path) {
            Ok(text) => toml::from_str(&text)
                .map(Some)
                .map_err(|error| CoreError::Config(format!("merge.toml: {error}"))),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    /// Conflicted paths whose index entry is still the blob recorded when
    /// the merge stopped (i.e. the user has not resolved and re-added them).
    fn unresolved_merge_conflicts(&self, state: &MergeState, index: &Index) -> Vec<String> {
        let mut unresolved = Vec::new();
        for (path, hex) in &state.conflict_ids {
            let Ok(recorded) = ObjectId::from_hex(hex) else {
                continue;
            };
            let current = index
                .entries()
                .iter()
                .find(|entry| &entry.path == path)
                .map(|entry| entry.blob_id);
            if current == Some(recorded) {
                unresolved.push(path.clone());
            }
        }
        unresolved
    }

    fn save_merge_state(&self, state: &MergeState) -> Result<(), CoreError> {
        let text =
            toml::to_string_pretty(state).map_err(|error| CoreError::Config(error.to_string()))?;
        atomic_write(&self.merge_state_path(), text.as_bytes())?;
        Ok(())
    }

    fn clear_merge_state(&self) -> Result<(), CoreError> {
        match fs::remove_file(self.merge_state_path()) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    fn ancestor_depths(&self, start: CommitId) -> Result<BTreeMap<CommitId, usize>, CoreError> {
        let mut depths = BTreeMap::new();
        let mut stack = vec![(start, 0usize)];
        while let Some((id, distance)) = stack.pop() {
            if id.is_zero() {
                continue;
            }
            if let Some(existing) = depths.get(&id) {
                if *existing <= distance {
                    continue;
                }
            }
            depths.insert(id, distance);
            let commit = self.read_commit_id(id)?;
            for parent in commit.parent_ids() {
                stack.push((parent, distance + 1));
            }
        }
        Ok(depths)
    }

    /// True when `ancestor` is reachable from `descendant` through parents.
    pub fn is_ancestor(&self, ancestor: ObjectId, descendant: ObjectId) -> Result<bool, CoreError> {
        if ancestor == descendant {
            return Ok(true);
        }
        if ancestor.is_zero() || descendant.is_zero() {
            return Ok(false);
        }
        Ok(self
            .ancestor_depths(descendant.into())?
            .contains_key(&ancestor.into()))
    }

    /// Merge targets are revisions (`HEAD`, tags, ids) or line names.
    fn resolve_merge_target(&self, spec: &str) -> Result<ObjectId, CoreError> {
        if let Ok(id) = self.resolve_revision(spec) {
            return Ok(id);
        }
        let line = self.resolve_line(spec)?;
        let head = self.line_head(line)?;
        if head.is_zero() {
            return Err(CoreError::Config(format!(
                "line {spec} has no commits to merge"
            )));
        }
        Ok(head)
    }

    /// Lowest common ancestor. Multiple equally-good bases (criss-cross) are
    /// rejected instead of producing a virtual merge base (D11).
    pub fn merge_base(&self, ours: ObjectId, theirs: ObjectId) -> Result<ObjectId, CoreError> {
        let ours_depths = self.ancestor_depths(ours.into())?;
        let theirs_depths = self.ancestor_depths(theirs.into())?;
        let mut best: Option<(usize, CommitId)> = None;
        let mut ties = 0usize;
        for (id, ours_distance) in &ours_depths {
            let Some(theirs_distance) = theirs_depths.get(id) else {
                continue;
            };
            let score = ours_distance + theirs_distance;
            match best {
                None => {
                    best = Some((score, *id));
                    ties = 1;
                }
                Some((best_score, _)) if score < best_score => {
                    best = Some((score, *id));
                    ties = 1;
                }
                Some((best_score, _)) if score == best_score => ties += 1,
                _ => {}
            }
        }
        match best {
            None => Ok(ObjectId::ZERO),
            Some((_, _)) if ties > 1 => Err(CoreError::Config(format!(
                "multiple merge bases ({ties}) are not supported; merge the branches manually"
            ))),
            Some((_, id)) => Ok(id.as_object()),
        }
    }

    /// 3-way merge `revision` into the current line (D11).
    pub fn merge(
        &self,
        revision: &str,
        signer: Option<&[u8; 32]>,
        message: Option<&str>,
    ) -> Result<MergeReport, CoreError> {
        self.with_repo_line_tx(|tx| self.merge_tx(tx, revision, signer, message))
    }

    fn merge_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        revision: &str,
        signer: Option<&[u8; 32]>,
        message: Option<&str>,
    ) -> Result<MergeReport, CoreError> {
        self.recover_locked(tx)?;
        if self.merge_state()?.is_some() {
            return Err(CoreError::Config(
                "merge already in progress; run `metro merge --abort` or commit".to_owned(),
            ));
        }
        let reference = self.ref_state()?;
        let ours = reference.head;
        if ours.is_zero() {
            return Err(CoreError::Config(
                "cannot merge into a line without commits".to_owned(),
            ));
        }
        let theirs = self.resolve_merge_target(revision)?;
        if theirs == ours {
            return Ok(MergeReport {
                outcome: MergeOutcome::UpToDate,
                ours,
                theirs,
                base: ours,
                commit: None,
                conflicts: Vec::new(),
            });
        }
        let status = self.status()?;
        if !status.staged.is_empty() || !status.unstaged.is_empty() {
            return Err(CoreError::Config(
                "working tree has changes; commit or reset before merging".to_owned(),
            ));
        }
        if self.is_ancestor(ours, theirs)? {
            let (entries, mounts) = self.tree_entries_and_mounts_at(theirs)?;
            let generation = reference
                .generation
                .checked_add(1)
                .ok_or_else(|| CoreError::CorruptRef("generation overflow".to_owned()))?;
            let index = self.checkout_entries(&entries, self.line_id, theirs, generation, false)?;
            self.checkout_mounts(&mounts, false)?;
            self.write_index_file_tx(tx, &index, &self.index_path())?;
            tx.flush_pending()?;
            self.write_ref_update_tx(tx, &self.refs, reference.generation, theirs.into())?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "merge.fast-forward",
                theirs,
                self.durability(),
            );
            return Ok(MergeReport {
                outcome: MergeOutcome::FastForward,
                ours,
                theirs,
                base: ours,
                commit: Some(theirs),
                conflicts: Vec::new(),
            });
        }
        if self.is_ancestor(theirs, ours)? {
            return Ok(MergeReport {
                outcome: MergeOutcome::UpToDate,
                ours,
                theirs,
                base: theirs,
                commit: None,
                conflicts: Vec::new(),
            });
        }
        let base = self.merge_base(ours, theirs)?;
        if base.is_zero() {
            return Err(CoreError::Config(
                "the two histories have no common ancestor".to_owned(),
            ));
        }
        let base_tree = self.read_commit(base)?.tree();
        let ours_tree = self.read_commit(ours)?.tree();
        let theirs_tree = self.read_commit(theirs)?.tree();
        let theirs_short = theirs.to_hex();
        let label = &theirs_short[..8];
        let merged = crate::merge::merge_trees_with(
            &self.store,
            tx,
            Some(base_tree),
            ours_tree,
            theirs_tree,
            "HEAD",
            label,
        )?;
        tx.flush_pending()?;
        let entries = crate::merge::merged_entries(&self.store, &merged)?;
        let mounts = crate::merge::merged_mounts(&merged);
        let index =
            self.checkout_entries(&entries, self.line_id, ours, reference.generation, false)?;
        self.checkout_mounts(&mounts, false)?;
        self.write_index_file_tx(tx, &index, &self.index_path())?;
        if merged.has_conflicts() {
            let conflicts: Vec<String> = merged
                .conflicts
                .iter()
                .map(|conflict| conflict.path.clone())
                .collect();
            // Remember the index content for each conflicted path so `commit`
            // can tell "still the merge result" from "the user resolved it".
            let conflict_ids: BTreeMap<String, String> = entries
                .iter()
                .filter(|entry| conflicts.iter().any(|path| path == &entry.path))
                .map(|entry| (entry.path.clone(), entry.blob_id.to_hex()))
                .collect();
            self.save_merge_state(&MergeState {
                ours: ours.to_hex(),
                theirs: theirs.to_hex(),
                base: base.to_hex(),
                target: revision.to_owned(),
                generation: reference.generation,
                conflicts: conflicts.clone(),
                conflict_ids,
            })?;
            tx.flush_pending()?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "merge.conflict",
                theirs,
                self.durability(),
            );
            return Ok(MergeReport {
                outcome: MergeOutcome::Conflicts,
                ours,
                theirs,
                base,
                commit: None,
                conflicts,
            });
        }
        let tree_id = write_tree_with_limits(tx, &entries, &mounts, self.config.max_path_bytes)?;
        let identity = Identity::new(
            self.config.user.name.clone(),
            self.config.user.email.clone(),
            now_ns(),
            0,
        );
        let text = message
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Merge {revision}"));
        let commit = Commit::new(
            vec![ours, theirs],
            tree_id,
            identity.clone(),
            identity,
            text,
            self.line_id,
        )?;
        let commit = match signer {
            Some(secret) => {
                let payload = metro_format::commit_signing_payload(&commit);
                let signed = metro_sign::commit_message(&payload);
                let signature = metro_sign::sign(secret, &signed)
                    .map_err(|error| CoreError::Config(error.to_string()))?;
                commit.with_signature(CommitSignature::ed25519(signature))?
            }
            None => commit,
        };
        let commit_id = tx.write_object_deferred(&Object::Commit(commit))?;
        self.verify_new_commit(commit_id.into(), tree_id.into())?;
        tx.flush_pending()?;
        let generation = reference
            .generation
            .checked_add(1)
            .ok_or_else(|| CoreError::CorruptRef("generation overflow".to_owned()))?;
        let mut index = index;
        index.head = commit_id;
        index.index_generation = generation;
        index.written_at_ns = now_ns();
        self.write_index_file_tx(tx, &index, &self.index_path())?;
        self.write_ref_update_tx(tx, &self.refs, reference.generation, commit_id.into())?;
        let _ = crate::audit::record_with(&self.metro_dir, "merge", commit_id, self.durability());
        Ok(MergeReport {
            outcome: MergeOutcome::Clean,
            ours,
            theirs,
            base,
            commit: Some(commit_id),
            conflicts: Vec::new(),
        })
    }

    /// Restore HEAD, index and worktree to the state before the merge started.
    pub fn merge_abort(&self) -> Result<(), CoreError> {
        self.with_repo_line_tx(|tx| self.merge_abort_tx(tx))
    }

    fn merge_abort_tx(&self, tx: &metro_vrw::Tx<'_>) -> Result<(), CoreError> {
        let state = self
            .merge_state()?
            .ok_or_else(|| CoreError::Config("no merge in progress".to_owned()))?;
        let ours = ObjectId::from_hex(&state.ours)
            .map_err(|_| CoreError::CorruptRef("invalid merge ours id".to_owned()))?;
        let reference = self.ref_state()?;
        if reference.head != ours {
            return Err(CoreError::Config(
                "HEAD moved during the merge; refusing to abort".to_owned(),
            ));
        }
        let (ours_entries, ours_mounts) = self.tree_entries_and_mounts_at(ours)?;
        let ours_paths: BTreeSet<&str> = ours_entries
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        // Paths added by the merge are tracked in the current index; remove the
        // files so the worktree matches the pre-merge state. Untracked files are
        // not in the index and are left alone.
        let current = self.read_index()?;
        for entry in current.entries() {
            if ours_paths.contains(entry.path.as_str()) {
                continue;
            }
            let path = worktree::safe_worktree_path(&self.root, &entry.path)?;
            match fs::remove_file(&path) {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        let index =
            self.checkout_entries(&ours_entries, self.line_id, ours, state.generation, true)?;
        self.checkout_mounts(&ours_mounts, true)?;
        self.write_index_file_tx(tx, &index, &self.index_path())?;
        tx.flush_pending()?;
        self.clear_merge_state()?;
        let _ = crate::audit::record_with(&self.metro_dir, "merge.abort", ours, self.durability());
        Ok(())
    }

    /// Finish a merge that stopped with conflicts, after the user resolved
    /// and re-added the conflicted files.
    ///
    /// Refuses when no merge is in progress, or when any conflicted path
    /// still holds the blob recorded at merge time (the same check that
    /// blocks a plain `commit`). Otherwise the merge is committed through
    /// the normal commit path, so the new commit's parents are
    /// `[ours, theirs]` and the merge state is cleared.
    pub fn finish_merge(
        &self,
        message: Option<&str>,
        signer: Option<&[u8; 32]>,
    ) -> Result<ObjectId, CoreError> {
        self.with_repo_line_tx(|tx| self.finish_merge_tx(tx, message, signer))
    }

    fn finish_merge_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        message: Option<&str>,
        signer: Option<&[u8; 32]>,
    ) -> Result<ObjectId, CoreError> {
        self.recover_locked(tx)?;
        let state = self.merge_state()?.ok_or_else(|| {
            CoreError::Config("no merge in progress; start one with `metro merge <rev>`".to_owned())
        })?;
        let index = self.read_index()?;
        let unresolved = self.unresolved_merge_conflicts(&state, &index);
        if !unresolved.is_empty() {
            return Err(CoreError::Config(format!(
                "unresolved merge conflict: {}; resolve the file(s) and `metro add` them, or run `metro merge --abort`",
                unresolved.join(", ")
            )));
        }
        let text = message
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Merge {}", state.target));
        self.commit_with_tx(tx, &text, &[], false, signer, &[], false)
    }

    /// Create a commit even when the tree is empty (used to seed an empty
    /// sideline so its Mount has a valid head).
    pub fn commit_empty(&self, message: &str) -> Result<ObjectId, CoreError> {
        self.commit_internal(message, &[], true, None, &[], false)
    }

    /// Remove a sideline: verify the central backup, remove the Mount from the
    /// current parent state, delete the nested checkout, and drop the registry
    /// entry. The backup is kept and is mandatory even with `force`.
    pub fn remove_sideline(&self, path: &str, force: bool) -> Result<(), CoreError> {
        let relative = worktree::normalize_relative(path)?;
        self.with_repo_line_tx(|tx| {
            self.recover_locked(tx)?;
            if self.merge_state()?.is_some() {
                return Err(CoreError::Config(
                    "merge in progress; finish or abort it before removing a sideline".to_owned(),
                ));
            }
            let mut registry = crate::sideline::Sidelines::read(&self.metro_dir)?;
            let entry = registry
                .sidelines
                .values()
                .find(|entry| entry.path == relative)
                .cloned()
                .ok_or_else(|| CoreError::SidelineNotFound(relative.clone()))?;
            let root = worktree::safe_worktree_path(&self.root, &relative)?;
            let has_nested = root.join(crate::sideline::SIDELINE_DIR).is_dir();

            let mut nested_head = None;
            let mut _nested_lock = None;
            if has_nested {
                let nested = Repository::open_named(&root, crate::sideline::SIDELINE_DIR)?
                    .with_lock_timeout(self.lock_timeout);
                _nested_lock = Some(nested.repo_lock()?);
                nested_head = Some(nested.head()?);
                if !force {
                    let status = nested.status()?;
                    if !status.staged.is_empty()
                        || !status.unstaged.is_empty()
                        || !status.untracked.is_empty()
                    {
                        return Err(CoreError::Config(format!(
                            "sideline {relative} has uncommitted changes; commit them or use --force"
                        )));
                    }
                }
            }

            // A valid central backup is required even for --force: force only
            // discards dirty work, never the ability to restore history.
            self.verify_sideline_backup(&entry, nested_head)?;

            // The parent must not have staged/unstaged changes that would be
            // captured by the Mount-removal commit.
            let status = self.status()?;
            if !status.staged.is_empty() || !status.unstaged.is_empty() {
                return Err(CoreError::Config(
                    "parent has uncommitted changes; commit or reset before removing a sideline"
                        .to_owned(),
                ));
            }

            let head = self.head()?;
            let mounts = if head.is_zero() {
                Vec::new()
            } else {
                self.tree_entries_and_mounts_at(head)?.1
            };
            if mounts.iter().any(|mount| mount.path == relative) {
                self.commit_with_tx(
                    tx,
                    &format!("sideline remove {relative}"),
                    &[],
                    false,
                    None,
                    std::slice::from_ref(&relative),
                    false,
                )?;
            }

            if root.exists() {
                fs::remove_dir_all(&root)?;
            }
            registry.sidelines.remove(&entry.id);
            registry.write(&self.metro_dir)?;
            let _ = crate::audit::record_with(&self.metro_dir, "sideline.remove", ObjectId::ZERO, self.durability());
            Ok(())
        })
    }

    /// Check that the central backup has a complete closure of its recorded
    /// head, and that it is not stale relative to the nested checkout.
    fn verify_sideline_backup(
        &self,
        entry: &crate::sideline::SidelineEntry,
        nested_head: Option<ObjectId>,
    ) -> Result<(), CoreError> {
        let meta_path = crate::sideline::pack_meta_path(&self.metro_dir, &entry.id);
        let text = fs::read_to_string(&meta_path).map_err(|_| {
            CoreError::Config(format!(
                "sideline {} has no central backup; run `metro line sideline pack {}` first",
                entry.path, entry.path
            ))
        })?;
        let meta: crate::sideline::PackMeta = toml::from_str(&text)
            .map_err(|error| CoreError::Config(format!("pack.toml: {error}")))?;
        let head = ObjectId::from_hex(&meta.head)
            .map_err(|_| CoreError::CorruptRef("invalid packed sideline head".to_owned()))?;
        if let Some(nested) = nested_head {
            if nested != head {
                return Err(CoreError::Config(format!(
                    "central backup for {} is stale; run `metro line sideline pack {}`",
                    entry.path, entry.path
                )));
            }
        }
        let backup_dir = crate::sideline::pack_dir(&self.metro_dir, &entry.id);
        let store = ObjectStore::new(&backup_dir, self.store.max_object_size());
        let mut roots = crate::reachability::Roots::default();
        roots.entries.push(crate::reachability::Root {
            id: head,
            kind: crate::reachability::RootKind::Tombstone,
            source: format!("sideline backup {}", entry.id),
        });
        let analysis = crate::reachability::walk(&store, &roots, self.config.max_path_bytes);
        if !analysis.ok() {
            let first = analysis
                .errors
                .first()
                .map(|issue| issue.message.clone())
                .unwrap_or_default();
            return Err(CoreError::Config(format!(
                "central backup for {} is incomplete: {first}",
                entry.path
            )));
        }
        Ok(())
    }

    fn commit_internal(
        &self,
        message: &str,
        extra_mounts: &[MountEntry],
        allow_empty: bool,
        signer: Option<&[u8; 32]>,
        remove_mounts: &[String],
        amend: bool,
    ) -> Result<ObjectId, CoreError> {
        let mut outcome = None;
        self.vrw
            .transaction(Scope::Line(self.line_id), Actor::Core, |tx| {
                outcome = Some((|| {
                    self.ensure_apply_ready()?;
                    self.commit_with_tx(
                        tx,
                        message,
                        extra_mounts,
                        allow_empty,
                        signer,
                        remove_mounts,
                        amend,
                    )
                })());
                Ok(())
            })?;
        outcome.unwrap_or_else(|| {
            Err(CoreError::Config(
                "commit transaction ended without a result".to_owned(),
            ))
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn commit_with_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        message: &str,
        extra_mounts: &[MountEntry],
        allow_empty: bool,
        signer: Option<&[u8; 32]>,
        remove_mounts: &[String],
        amend: bool,
    ) -> Result<ObjectId, CoreError> {
        if message.trim().is_empty() {
            return Err(CoreError::EmptyCommitMessage);
        }
        self.ensure_line_open()?;
        self.recover_locked(tx)?;
        let index = self.read_index()?;
        self.commit_index_with_tx(
            tx,
            index,
            message,
            extra_mounts,
            allow_empty,
            signer,
            remove_mounts,
            amend,
        )
    }

    /// Commit an index assembled in memory.
    ///
    /// `repo.apply` stages into a local `Index` and commits it in one
    /// transaction (M-20 / M-23): if the commit fails, the on-disk index was
    /// never written, so no phantom staged entries remain.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_index_with_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        index: Index,
        message: &str,
        extra_mounts: &[MountEntry],
        allow_empty: bool,
        signer: Option<&[u8; 32]>,
        remove_mounts: &[String],
        amend: bool,
    ) -> Result<ObjectId, CoreError> {
        self.commit_index_with_tx_hook(
            tx,
            index,
            message,
            extra_mounts,
            allow_empty,
            signer,
            remove_mounts,
            amend,
            |_, _, _| Ok(()),
        )
    }

    /// `commit_index_with_tx` plus a hook called after `index.next` is written
    /// and before the ref is replaced.
    ///
    /// `repo.apply` records the commit id in its crash marker there (M-26).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn commit_index_with_tx_hook<F>(
        &self,
        tx: &metro_vrw::Tx<'_>,
        index: Index,
        message: &str,
        extra_mounts: &[MountEntry],
        allow_empty: bool,
        signer: Option<&[u8; 32]>,
        remove_mounts: &[String],
        amend: bool,
        before_ref: F,
    ) -> Result<ObjectId, CoreError>
    where
        F: FnOnce(&metro_vrw::Tx<'_>, ObjectId, &Index) -> Result<(), CoreError>,
    {
        if message.trim().is_empty() {
            return Err(CoreError::EmptyCommitMessage);
        }
        let ref_state = self.ref_state()?;
        // The index entries are the staged tree. If the ref moved after
        // `recover_locked` (external push, another process), committing would
        // record a tree that silently reverts those commits (M-15).
        if index.head != ref_state.head || index.index_generation != ref_state.generation {
            return Err(CoreError::RebaseRequired(rebase_message(
                Some(index.head),
                ref_state.head,
            )));
        }
        // A v1 index's `head` was overwritten on every save, so even a
        // matching head does not prove the entries were staged against it.
        // Committing could silently revert an external head move.
        if index.base_assumed {
            return Err(base_assumed_rebase_required());
        }
        if amend && ref_state.head.is_zero() {
            return Err(CoreError::UnbornHead);
        }
        let mut mounts = self.tree_entries_and_mounts_at(ref_state.head)?.1;
        mounts.retain(|mount| !remove_mounts.iter().any(|path| path == &mount.path));
        for extra in extra_mounts {
            mounts.retain(|mount| mount.path != extra.path);
            mounts.push(extra.clone());
        }
        for entry in index.entries() {
            if path_under_mount(&entry.path, &mounts) {
                return Err(CoreError::InvalidPath(entry.path.clone()));
            }
        }
        if index.entries().is_empty()
            && mounts.is_empty()
            && ref_state.head.is_zero()
            && !allow_empty
        {
            return Err(CoreError::NoChanges);
        }
        let merge_state = self.merge_state()?;
        if amend && merge_state.is_some() {
            return Err(CoreError::Config(
                "merge in progress; finish or abort the merge before `commit --amend`".to_owned(),
            ));
        }
        if let Some(state) = &merge_state {
            let unresolved = self.unresolved_merge_conflicts(state, &index);
            if !unresolved.is_empty() {
                return Err(CoreError::Config(format!(
                    "unresolved merge conflict: {}; resolve the file(s) and `metro add` them, or run `metro merge --abort`",
                    unresolved.join(", ")
                )));
            }
        }
        let tree_start = profile::stamp();
        let tree_id =
            write_tree_with_limits(tx, index.entries(), &mounts, self.config.max_path_bytes)?;
        profile::since(profile::TREE_BUILD, tree_start);

        let parents = if amend {
            self.read_commit(ref_state.head)?.parents().to_vec()
        } else if let Some(state) = &merge_state {
            let ours = ObjectId::from_hex(&state.ours)
                .map_err(|_| CoreError::CorruptRef("invalid merge ours id".to_owned()))?;
            let theirs = ObjectId::from_hex(&state.theirs)
                .map_err(|_| CoreError::CorruptRef("invalid merge theirs id".to_owned()))?;
            if ref_state.head != ours {
                return Err(CoreError::Config(
                    "HEAD moved during the merge; refusing to commit".to_owned(),
                ));
            }
            vec![ours, theirs]
        } else if ref_state.head.is_zero() {
            Vec::new()
        } else {
            let parent = self.read_commit(ref_state.head)?;
            if parent.tree() == tree_id {
                return Err(CoreError::NoChanges);
            }
            vec![ref_state.head]
        };

        let identity = Identity::new(
            self.config.user.name.clone(),
            self.config.user.email.clone(),
            now_ns(),
            0,
        );
        let commit = Commit::new(
            parents,
            tree_id,
            identity.clone(),
            identity,
            message,
            self.line_id,
        )?;
        let commit = match signer {
            Some(secret) => {
                let payload = metro_format::commit_signing_payload(&commit);
                let signed = metro_sign::commit_message(&payload);
                let signature = metro_sign::sign(secret, &signed)
                    .map_err(|error| CoreError::Config(error.to_string()))?;
                commit.with_signature(CommitSignature::ed25519(signature))?
            }
            None => commit,
        };
        let commit_id = tx.write_object_deferred(&Object::Commit(commit))?;
        self.verify_new_commit(commit_id.into(), tree_id.into())?;
        tx.flush_pending()?;

        let next_generation = ref_state
            .generation
            .checked_add(1)
            .ok_or_else(|| CoreError::CorruptRef("generation overflow".to_owned()))?;
        let mut next_index = index;
        next_index.head = commit_id;
        next_index.index_generation = next_generation;
        next_index.written_at_ns = now_ns();
        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::BeforeIndexNextWrite)?;
        self.write_index_file_tx(tx, &next_index, &self.index_next_path())?;
        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::AfterIndexNextWrite)?;

        before_ref(tx, commit_id, &next_index)?;

        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::BeforeRefReplace)?;
        self.write_ref_update_tx(tx, &self.refs, ref_state.generation, commit_id.into())?;
        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::AfterRefReplace)?;

        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::BeforeIndexApply)?;
        self.rename_index_file_tx(tx, &self.index_next_path(), &self.index_path())?;
        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::AfterIndexApply)?;
        let _ = crate::audit::record_with(&self.metro_dir, "commit", commit_id, self.durability());
        if merge_state.is_some() {
            self.clear_merge_state()?;
        }
        Ok(commit_id)
    }

    // ---------------------------------------------------------------- history

    pub fn log(&self, max: usize) -> Result<Vec<LogEntry>, CoreError> {
        self.log_from(self.head()?, max)
    }

    /// Walk first parents from `revision`, newest first.
    pub fn log_at(&self, revision: &str, max: usize) -> Result<Vec<LogEntry>, CoreError> {
        let start = self.resolve_revision(revision)?;
        self.log_from(start, max)
    }

    /// Commits reachable from `to` but not from `from` (`from..to`), walking
    /// first parents from `to` newest first.
    pub fn log_range(&self, from: &str, to: &str, max: usize) -> Result<Vec<LogEntry>, CoreError> {
        let excluded = self.reachable_from(self.resolve_revision(from)?)?;
        let mut current = self.resolve_revision(to)?;
        let mut out = Vec::new();
        while !current.is_zero() && out.len() < max {
            let commit = self.read_commit(current)?;
            let next = commit.parents().first().copied().unwrap_or(ObjectId::ZERO);
            if !excluded.contains(&current) {
                out.push(LogEntry {
                    id: current,
                    commit,
                });
            }
            current = next;
        }
        Ok(out)
    }

    fn log_from(&self, start: ObjectId, max: usize) -> Result<Vec<LogEntry>, CoreError> {
        let mut out = Vec::new();
        let mut current = start;
        while !current.is_zero() && out.len() < max {
            let commit = self.read_commit(current)?;
            let next = commit.parents().first().copied().unwrap_or(ObjectId::ZERO);
            out.push(LogEntry {
                id: current,
                commit,
            });
            current = next;
        }
        Ok(out)
    }

    /// Every commit reachable from `start`, following all parents.
    fn reachable_from(&self, start: ObjectId) -> Result<HashSet<ObjectId>, CoreError> {
        let mut seen = HashSet::new();
        let mut stack = vec![start];
        while let Some(id) = stack.pop() {
            if id.is_zero() || !seen.insert(id) {
                continue;
            }
            let commit = self.read_commit(id)?;
            stack.extend(commit.parents().iter().copied());
        }
        Ok(seen)
    }

    /// Resolve a revision expression.
    ///
    /// Besides `HEAD` / `@`, tags and hex ids, the git-style parent suffixes
    /// are supported: `rev~N` follows the first parent N times and `rev^N`
    /// selects the Nth parent (1-based; `^` == `^1`). Suffixes compose left to
    /// right, so `HEAD~2^2` means "first parent twice, then second parent".
    pub fn resolve_revision(&self, revision: &str) -> Result<ObjectId, CoreError> {
        let value = revision.trim();
        let Some((base, steps)) = parse_revision_steps(value) else {
            return Err(CoreError::InvalidRevision(revision.to_owned()));
        };
        let mut id = self.resolve_revision_base(base, revision)?;
        for step in steps {
            id = match step {
                RevisionStep::FirstParent(times) => {
                    let mut current = id;
                    for _ in 0..times {
                        current = self.revision_parent(current, 1, revision)?;
                    }
                    current
                }
                RevisionStep::Parent(index) => self.revision_parent(id, index, revision)?,
            };
        }
        Ok(id)
    }

    fn resolve_revision_base(&self, value: &str, revision: &str) -> Result<ObjectId, CoreError> {
        if value == "HEAD" || value == "@" {
            let head = self.head()?;
            if head.is_zero() {
                return Err(CoreError::UnbornHead);
            }
            return Ok(head);
        }
        // Tags are revisions too: `show v1`, `checkout v1`, `merge v1`.
        if let Some(tag) = self.tag_target(value)? {
            return Ok(tag);
        }
        let value = value.strip_prefix("b3:").unwrap_or(value);
        if value.is_empty()
            || value.len() > 64
            || !value.bytes().all(|byte| byte.is_ascii_hexdigit())
        {
            return Err(CoreError::InvalidRevision(revision.to_owned()));
        }
        let lower = value.to_ascii_lowercase();
        if lower.len() == 64 {
            let id = ObjectId::from_hex(&lower)
                .map_err(|_| CoreError::InvalidRevision(revision.to_owned()))?;
            if !self.store.exists(id) {
                return Err(CoreError::RevisionNotFound(revision.to_owned()));
            }
            return Ok(id);
        }
        if lower.len() < 8 {
            return Err(CoreError::InvalidRevision(revision.to_owned()));
        }
        let matches: Vec<ObjectId> = self
            .store
            .list_object_ids()?
            .into_iter()
            .filter(|id| id.to_hex().starts_with(&lower))
            .collect();
        match matches.len() {
            1 => Ok(matches[0]),
            0 => Err(CoreError::RevisionNotFound(revision.to_owned())),
            _ => Err(CoreError::AmbiguousRevision(revision.to_owned())),
        }
    }

    /// Parent `index` (1-based) of the commit `id`, for `rev~` / `rev^`.
    fn revision_parent(
        &self,
        id: ObjectId,
        index: usize,
        revision: &str,
    ) -> Result<ObjectId, CoreError> {
        let commit = match self.store.read(id) {
            Ok(Object::Commit(commit)) => commit,
            Ok(other) => {
                return Err(CoreError::InvalidRevision(format!(
                    "{revision} is a {:?}, not a commit",
                    other.object_type()
                )))
            }
            Err(StorageError::ObjectNotFound(_)) => {
                return Err(CoreError::RevisionNotFound(revision.to_owned()))
            }
            Err(error) => return Err(error.into()),
        };
        commit
            .parents()
            .get(index - 1)
            .copied()
            .ok_or_else(|| CoreError::RevisionNotFound(revision.to_owned()))
    }

    // ----------------------------------------------------------------- trees

    pub fn head_tree_entries(&self) -> Result<Vec<IndexEntry>, CoreError> {
        self.tree_entries_at(self.head()?)
    }

    fn tree_entries_at(&self, head: ObjectId) -> Result<Vec<IndexEntry>, CoreError> {
        if head.is_zero() {
            return Ok(Vec::new());
        }
        let commit = self.read_commit(head)?;
        self.flatten_tree(commit.tree())
    }

    fn tree_entries_and_mounts_at(
        &self,
        head: ObjectId,
    ) -> Result<(Vec<IndexEntry>, Vec<MountEntry>), CoreError> {
        if head.is_zero() {
            return Ok((Vec::new(), Vec::new()));
        }
        let commit = self.read_commit(head)?;
        flatten_tree_with_mounts(&self.store, commit.tree())
    }

    pub fn revision_tree_entries(&self, revision: &str) -> Result<Vec<IndexEntry>, CoreError> {
        let id = self.resolve_revision(revision)?;
        match self.store.read(id)? {
            Object::Commit(commit) => self.flatten_tree(commit.tree()),
            Object::Tree(_) => self.flatten_tree(id),
            other => Err(CoreError::InvalidRevision(format!(
                "{revision} is a {:?}, not a tree",
                other.object_type()
            ))),
        }
    }

    /// Flatten a commit's tree into index entries.
    pub fn tree_entries_at_commit(
        &self,
        commit_id: ObjectId,
    ) -> Result<Vec<IndexEntry>, CoreError> {
        if commit_id.is_zero() {
            return Ok(Vec::new());
        }
        Ok(self.tree_entries_and_mounts_at(commit_id)?.0)
    }

    pub fn tree_entries(&self, tree_id: ObjectId) -> Result<Vec<IndexEntry>, CoreError> {
        self.flatten_tree(tree_id)
    }

    /// Typed tree read (M-14).
    pub fn tree_entries_typed(&self, tree_id: TreeId) -> Result<Vec<IndexEntry>, CoreError> {
        self.flatten_tree(tree_id.as_object())
    }

    fn flatten_tree(&self, tree_id: ObjectId) -> Result<Vec<IndexEntry>, CoreError> {
        let mut entries = Vec::new();
        flatten_tree(&self.store, tree_id, "", &mut entries)?;
        Ok(entries)
    }

    // -------------------------------------------------------------- checkout

    /// Update the working tree and index to match `revision`. The ref is not
    /// moved. Untracked files are never deleted.
    pub fn checkout(&self, revision: &str) -> Result<(), CoreError> {
        self.checkout_inner(revision, false)
    }

    /// Checkout that overwrites staged and dirty tracked files explicitly.
    /// Untracked files are still never deleted or overwritten.
    pub fn checkout_force(&self, revision: &str) -> Result<(), CoreError> {
        self.checkout_inner(revision, true)
    }

    fn checkout_inner(&self, revision: &str, force: bool) -> Result<(), CoreError> {
        self.with_line_tx(|tx| self.checkout_inner_tx(tx, revision, force))
    }

    fn checkout_inner_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        revision: &str,
        force: bool,
    ) -> Result<(), CoreError> {
        if self.merge_state()?.is_some() {
            return Err(CoreError::Config(
                "merge in progress; finish the merge or run `metro merge --abort` before checkout"
                    .to_owned(),
            ));
        }
        match self.recover_locked(tx) {
            Ok(()) => {}
            Err(CoreError::RebaseRequired(_)) if force => {
                // `checkout --force` discards staged changes. A ref moved by an
                // external push leaves the index based on the old head; rebuild
                // it from the current ref instead of refusing until the user
                // runs `fsck --rebuild-index`.
                let ref_state = self.ref_state()?;
                let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
                self.write_index_file_tx(tx, &rebuilt, &self.index_path())?;
            }
            Err(error) => return Err(error),
        }
        let index_start = profile::stamp();
        let target = self.resolve_revision(revision)?;
        let (target_entries, target_mounts) = match self.store.read(target)? {
            Object::Commit(commit) => flatten_tree_with_mounts(&self.store, commit.tree())?,
            Object::Tree(_) => flatten_tree_with_mounts(&self.store, target)?,
            other => {
                return Err(CoreError::InvalidRevision(format!(
                    "{revision} is a {:?}, not a commit or tree",
                    other.object_type()
                )))
            }
        };
        profile::since(profile::CHECKOUT_INDEX, index_start);
        let ref_state = self.ref_state()?;
        let next_index = self.checkout_entries(
            &target_entries,
            self.line_id,
            ref_state.head,
            ref_state.generation,
            force,
        )?;
        let index_start = profile::stamp();
        self.write_index_file_tx(tx, &next_index, &self.index_path())?;
        profile::since(profile::CHECKOUT_INDEX, index_start);
        self.checkout_mounts(&target_mounts, force)?;
        Ok(())
    }

    fn checkout_mounts(&self, mounts: &[MountEntry], force: bool) -> Result<(), CoreError> {
        if mounts.is_empty() {
            return Ok(());
        }
        for mount in mounts {
            if mount.head.is_zero() {
                continue;
            }
            let root = worktree::safe_worktree_path(&self.root, &mount.path)?;
            if !root.join(sideline::SIDELINE_DIR).is_dir() {
                return Err(CoreError::SidelineNotFound(mount.path.clone()));
            }
            let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?
                .with_lock_timeout(self.lock_timeout);
            // Only materialize when the checkout matches the mount head. If the
            // sideline has newer commits, leave its worktree alone until the
            // parent merges the new head.
            if nested.head()? != mount.head {
                continue;
            }
            let revision = mount.head.to_hex();
            if force {
                nested.checkout_force(&revision)?;
            } else {
                nested.checkout(&revision)?;
            }
        }
        Ok(())
    }

    fn checkout_entries(
        &self,
        target_entries: &[IndexEntry],
        target_line: LineId,
        target_head: ObjectId,
        target_generation: u64,
        force: bool,
    ) -> Result<Index, CoreError> {
        let index = self.read_index()?;
        let ref_state = self.ref_state()?;
        let view = self.active_view()?;
        let in_view =
            |path: &str| -> bool { view.as_ref().map(|view| view.matches(path)).unwrap_or(true) };
        // Validate the target index (duplicates, case collisions, path rules)
        // before touching the working tree. The returned index is rebuilt after
        // the writes with real stat metadata.
        Index::new(
            target_line,
            target_head,
            target_generation,
            now_ns(),
            target_entries.to_vec(),
        )?;

        let target_map: BTreeMap<&str, &IndexEntry> = target_entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();
        let index_map: BTreeMap<&str, &IndexEntry> = index
            .entries()
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();

        // ---------------------------------------------------------- preflight
        let preflight_start = profile::stamp();
        let mut target_paths: Vec<PathBuf> = Vec::with_capacity(target_entries.len());
        for entry in target_entries {
            if entry.path.len() > self.config.max_path_bytes {
                return Err(CoreError::InvalidPath(entry.path.clone()));
            }
            if entry.mode == FileMode::Symlink {
                return Err(CoreError::SymlinkUnsupported(entry.path.clone()));
            }
            target_paths.push(self.root.join(&entry.path));
        }

        // Parent directories are validated once per directory (serial; about
        // 100 directories for 100k files).
        let path_start = profile::stamp();
        self.validate_checkout_parents(
            target_entries,
            &target_map,
            &index_map,
            index.written_at_ns,
            force,
        )?;
        profile::since(profile::CHECKOUT_PATH, path_start);

        // Per-entry checks (stat, dirty detection, directory replacement) are
        // independent. Parents are validated, so a direct join is safe.
        let workers = self
            .checkout_worker_count()
            .min(target_entries.len().max(1));
        let checks_start = profile::stamp();
        if workers <= 1 || target_entries.len() < 64 {
            for (entry, full) in target_entries.iter().zip(&target_paths) {
                if !in_view(&entry.path) {
                    continue;
                }
                self.check_checkout_entry(
                    entry,
                    full,
                    &target_map,
                    &index_map,
                    index.written_at_ns,
                    force,
                )?;
            }
        } else {
            let chunk = target_entries.len().div_ceil(workers);
            let mut collected: Vec<(usize, Vec<Result<(), CoreError>>)> = Vec::new();
            let mut panic_error: Option<CoreError> = None;
            let view_ref = view.as_ref();
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for (block, slice) in target_entries.chunks(chunk).enumerate() {
                    let paths = &target_paths[block * chunk..block * chunk + slice.len()];
                    let target_map = &target_map;
                    let index_map = &index_map;
                    handles.push(scope.spawn(move || -> (usize, Vec<Result<(), CoreError>>) {
                        let mut out = Vec::with_capacity(slice.len());
                        for (entry, full) in slice.iter().zip(paths) {
                            if let Some(view) = view_ref {
                                if !view.matches(&entry.path) {
                                    out.push(Ok(()));
                                    continue;
                                }
                            }
                            out.push(self.check_checkout_entry(
                                entry,
                                full,
                                target_map,
                                index_map,
                                index.written_at_ns,
                                force,
                            ));
                        }
                        (block, out)
                    }));
                }
                for handle in handles {
                    match handle.join() {
                        Ok(value) => collected.push(value),
                        Err(_) => {
                            if panic_error.is_none() {
                                panic_error = Some(CoreError::Config(
                                    "checkout preflight worker panicked".to_owned(),
                                ));
                            }
                        }
                    }
                }
            });
            if let Some(error) = panic_error {
                return Err(error);
            }
            // Report the first error in path order, not by thread completion.
            collected.sort_by_key(|(block, _)| *block);
            for (_, results) in collected {
                for result in results {
                    result?;
                }
            }
        }
        profile::since(profile::CHECKOUT_PATH, checks_start);

        // Paths that exist only in the current index are deleted by checkout;
        // they must be clean (or `force`) and must not be untracked conflicts.
        let delete_start = profile::stamp();
        for entry in index.entries() {
            if target_map.contains_key(entry.path.as_str()) {
                continue;
            }
            if !in_view(&entry.path) {
                continue;
            }
            let full = worktree::safe_worktree_path(&self.root, &entry.path)?;
            match fs::symlink_metadata(&full) {
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || worktree::is_reparse_point(&metadata) =>
                {
                    return Err(CoreError::SymlinkUnsupported(entry.path.clone()));
                }
                Ok(metadata) if metadata.is_file() => {
                    if !force
                        && self.hash_worktree_entry(&full, entry.is_chunked())? != entry.blob_id
                    {
                        return Err(CoreError::DirtyWorktree(entry.path.clone()));
                    }
                }
                Ok(_) => return Err(CoreError::UntrackedConflict(entry.path.clone())),
                Err(error) if worktree::is_missing(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }
        profile::since(profile::CHECKOUT_PATH, delete_start);

        // Refuse to discard staged changes unless forced.
        if !force {
            let head_entries = self.tree_entries_at(ref_state.head)?;
            let head_map: BTreeMap<&str, &IndexEntry> = head_entries
                .iter()
                .map(|entry| (entry.path.as_str(), entry))
                .collect();
            let staged = index.entries().len() != head_entries.len()
                || index
                    .entries()
                    .iter()
                    .any(|entry| match head_map.get(entry.path.as_str()) {
                        Some(head) => head.blob_id != entry.blob_id || head.mode != entry.mode,
                        None => true,
                    });
            if staged {
                return Err(CoreError::StagedChanges);
            }
        }
        profile::since(profile::CHECKOUT_PREFLIGHT, preflight_start);

        // ----------------------------------------------------------- mutation
        // Worktree writes are batched: temp + rename per file, then one fsync
        // per touched directory, then the index (written by the caller). A
        // crash leaves the old index and a partially updated worktree, which
        // `status` reports and a re-run repairs.
        let mut touched: BTreeSet<PathBuf> = BTreeSet::new();
        for entry in index.entries() {
            if target_map.contains_key(entry.path.as_str()) {
                continue;
            }
            if !in_view(&entry.path) {
                continue;
            }
            let full = worktree::safe_worktree_path(&self.root, &entry.path)?;
            match fs::remove_file(&full) {
                Ok(()) => {
                    if let Some(parent) = full.parent() {
                        touched.insert(parent.to_path_buf());
                        prune_empty_dirs(&self.root, parent)?;
                    }
                }
                Err(error) if worktree::is_missing(&error) => {}
                Err(error) => return Err(error.into()),
            }
        }

        // The index is rebuilt from the files actually written, so it carries
        // real size/mtime/ctime values. Without that, the next `status` or
        // checkout has to hash every file to learn it is clean.
        let mut written_entries: Vec<Option<IndexEntry>> = vec![None; target_entries.len()];
        let workers = self
            .checkout_worker_count()
            .min(target_entries.len().max(1));
        if workers <= 1 || target_entries.len() < 64 {
            for (index, (entry, full)) in target_entries.iter().zip(&target_paths).enumerate() {
                if !in_view(&entry.path) {
                    written_entries[index] = Some(entry.clone());
                    continue;
                }
                written_entries[index] =
                    Some(self.write_checkout_entry(entry, full, &mut touched)?);
            }
        } else {
            // Bounded parallel writes: each entry has a unique path, so workers
            // never race on a file. The first failure cancels the rest; the
            // index is only written after every worker has joined.
            let cancelled = std::sync::atomic::AtomicBool::new(false);
            let chunk = target_entries.len().div_ceil(workers);
            let view_ref = view.as_ref();
            let mut collected: Vec<(usize, Vec<IndexEntry>, BTreeSet<PathBuf>)> = Vec::new();
            let mut error: Option<CoreError> = None;
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for (block, slice) in target_entries.chunks(chunk).enumerate() {
                    let paths = &target_paths[block * chunk..block * chunk + slice.len()];
                    let cancelled = &cancelled;
                    handles.push(scope.spawn(
                        move || -> Result<(usize, Vec<IndexEntry>, BTreeSet<PathBuf>), CoreError> {
                            let mut local = BTreeSet::new();
                            let mut entries = Vec::with_capacity(slice.len());
                            for (entry, full) in slice.iter().zip(paths) {
                                if let Some(view) = view_ref {
                                    if !view.matches(&entry.path) {
                                        entries.push(entry.clone());
                                        continue;
                                    }
                                }
                                if cancelled.load(Ordering::Relaxed) {
                                    break;
                                }
                                match self.write_checkout_entry(entry, full, &mut local) {
                                    Ok(updated) => entries.push(updated),
                                    Err(found) => {
                                        cancelled.store(true, Ordering::Relaxed);
                                        return Err(found);
                                    }
                                }
                            }
                            Ok((block, entries, local))
                        },
                    ));
                }
                for handle in handles {
                    match handle.join() {
                        Ok(Ok(value)) => collected.push(value),
                        Ok(Err(found)) => {
                            if error.is_none() {
                                error = Some(found);
                            }
                        }
                        Err(_) => {
                            if error.is_none() {
                                error = Some(CoreError::Config(
                                    "checkout worker thread panicked".to_owned(),
                                ));
                            }
                        }
                    }
                }
            });
            if let Some(error) = error {
                return Err(error);
            }
            collected.sort_by_key(|(block, _, _)| *block);
            for (block, entries, dirs) in collected {
                for (offset, entry) in entries.into_iter().enumerate() {
                    written_entries[block * chunk + offset] = Some(entry);
                }
                touched.extend(dirs);
            }
        }
        let sync_start = profile::stamp();
        for dir in touched {
            if dir.is_dir() {
                metro_vrw::fsync_directory_with(&dir, self.durability())?;
                profile::counters::inc(profile::counters::WORKTREE_DIR_FSYNC);
            }
        }
        profile::since(profile::DIR_SYNC, sync_start);

        let updated: Vec<IndexEntry> = written_entries
            .into_iter()
            .map(|entry| {
                entry.ok_or_else(|| {
                    CoreError::Config("checkout did not write every entry".to_owned())
                })
            })
            .collect::<Result<_, _>>()?;
        Index::new(
            target_line,
            target_head,
            target_generation,
            now_ns(),
            updated,
        )
    }

    /// Write one destination file for `checkout`: read the object, temp+rename,
    /// apply the mode, then record the resulting stat metadata.
    ///
    /// Returning an updated `IndexEntry` keeps the index's stat cache valid, so
    /// the next `status` or checkout does not have to hash every file.
    fn write_checkout_entry(
        &self,
        entry: &IndexEntry,
        full: &Path,
        touched: &mut BTreeSet<PathBuf>,
    ) -> Result<IndexEntry, CoreError> {
        let read_start = profile::stamp();
        let bytes = self.blob_bytes(entry.blob_id)?;
        profile::since(profile::CHECKOUT_READ, read_start);
        metro_vrw::write_worktree_file(full, &bytes, touched)?;
        apply_mode(full, entry.mode)?;
        let metadata = fs::symlink_metadata(full)?;
        IndexEntry::new(
            entry.path.clone(),
            file_mode(&metadata),
            entry.blob_id,
            metadata.len(),
            metadata.modified().map(system_time_ns).unwrap_or(0),
            metadata.created().map(system_time_ns).unwrap_or(0),
            [0; 24],
            entry.flags,
        )
    }

    /// True when the worktree file still has the content and mode of `entry`.
    fn worktree_matches_entry(
        &self,
        full: &Path,
        metadata: &fs::Metadata,
        entry: &IndexEntry,
    ) -> Result<bool, CoreError> {
        if !metadata.is_file() || file_mode(metadata) != entry.mode {
            return Ok(false);
        }
        Ok(self.hash_worktree_entry(full, entry.is_chunked())? == entry.blob_id)
    }

    /// Build an index entry from the worktree metadata for a known object.
    fn entry_from_worktree(
        &self,
        entry: &IndexEntry,
        metadata: &fs::Metadata,
    ) -> Result<IndexEntry, CoreError> {
        IndexEntry::new(
            entry.path.clone(),
            file_mode(metadata),
            entry.blob_id,
            metadata.len(),
            metadata.modified().map(system_time_ns).unwrap_or(0),
            metadata.created().map(system_time_ns).unwrap_or(0),
            [0; 24],
            entry.flags,
        )
    }

    /// Workers for checkout writes. `METRO_CHECKOUT_WORKERS` overrides the add
    /// setting so checkout can be tuned separately from `add`.
    fn checkout_workers(&self) -> usize {
        if let Ok(value) = std::env::var("METRO_CHECKOUT_WORKERS") {
            if let Ok(workers) = value.parse::<usize>() {
                if (1..=64).contains(&workers) {
                    return workers;
                }
            }
        }
        self.worker_count()
    }

    /// Worker count after fault-injection gating. Fault injectors are
    /// thread-local and not inherited by workers, so injected runs must stay
    /// single-threaded to keep failures deterministic.
    fn checkout_worker_count(&self) -> usize {
        #[cfg(feature = "fault")]
        {
            if metro_storage::fault::is_active() {
                return 1;
            }
        }
        self.checkout_workers()
    }

    /// Validate every parent directory of the checkout target once.
    ///
    /// A parent may currently be a tracked file that the target replaces with a
    /// directory; that case is checked here. Doing it per unique prefix keeps
    /// the cost at O(directories) instead of O(files).
    fn validate_checkout_parents(
        &self,
        target_entries: &[IndexEntry],
        target_map: &BTreeMap<&str, &IndexEntry>,
        index_map: &BTreeMap<&str, &IndexEntry>,
        index_written_at: i64,
        force: bool,
    ) -> Result<(), CoreError> {
        let mut validated: BTreeSet<&str> = BTreeSet::new();
        for entry in target_entries {
            for (offset, _) in entry.path.match_indices('/') {
                let prefix = &entry.path[..offset];
                if !validated.insert(prefix) {
                    continue;
                }
                let prefix_path = worktree::safe_worktree_path(&self.root, prefix)?;
                if let Ok(metadata) = fs::symlink_metadata(&prefix_path) {
                    if metadata.is_file() {
                        if target_map.contains_key(prefix) {
                            return Err(CoreError::InvalidPath(entry.path.clone()));
                        }
                        match index_map.get(prefix) {
                            Some(previous) => {
                                let dirty_start = profile::stamp();
                                let clean = force
                                    || metadata_matches_entry(
                                        previous,
                                        &metadata,
                                        index_written_at,
                                    )
                                    || self
                                        .hash_worktree_entry(&prefix_path, previous.is_chunked())?
                                        == previous.blob_id;
                                profile::since(profile::CHECKOUT_DIRTY, dirty_start);
                                if !clean {
                                    return Err(CoreError::DirtyWorktree(prefix.to_owned()));
                                }
                            }
                            None => return Err(CoreError::UntrackedConflict(prefix.to_owned())),
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Check one destination path before checkout mutates the worktree.
    ///
    /// Rejects symlinks/reparse points, dirty tracked files (unless `force`) and
    /// untracked files that would be overwritten. The stat cache is consulted
    /// before hashing, so a clean tree does not read every file.
    fn check_checkout_entry(
        &self,
        entry: &IndexEntry,
        full: &Path,
        target_map: &BTreeMap<&str, &IndexEntry>,
        index_map: &BTreeMap<&str, &IndexEntry>,
        index_written_at: i64,
        force: bool,
    ) -> Result<(), CoreError> {
        match fs::symlink_metadata(full) {
            Ok(metadata)
                if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) =>
            {
                Err(CoreError::SymlinkUnsupported(entry.path.clone()))
            }
            Ok(metadata) if metadata.is_file() => {
                if let Some(previous) = index_map.get(entry.path.as_str()) {
                    let dirty_start = profile::stamp();
                    let clean = force
                        || metadata_matches_entry(previous, &metadata, index_written_at)
                        || self.hash_worktree_entry(full, previous.is_chunked())?
                            == previous.blob_id;
                    profile::since(profile::CHECKOUT_DIRTY, dirty_start);
                    if clean {
                        Ok(())
                    } else {
                        Err(CoreError::DirtyWorktree(entry.path.clone()))
                    }
                } else {
                    let dirty_start = profile::stamp();
                    let matches =
                        self.hash_worktree_entry(full, entry.is_chunked())? == entry.blob_id;
                    profile::since(profile::CHECKOUT_DIRTY, dirty_start);
                    if matches {
                        Ok(())
                    } else {
                        Err(CoreError::UntrackedConflict(entry.path.clone()))
                    }
                }
            }
            Ok(metadata) if metadata.is_dir() => {
                // A tracked directory becomes a file. Every path below it must
                // be tracked, clean, and absent from the target.
                let dirty_start = profile::stamp();
                for file in worktree::list_files_under(&self.root, &entry.path)? {
                    if target_map.contains_key(file.as_str()) {
                        return Err(CoreError::InvalidPath(entry.path.clone()));
                    }
                    match index_map.get(file.as_str()) {
                        Some(previous) => {
                            let file_path = worktree::safe_worktree_path(&self.root, &file)?;
                            let clean = force
                                || self.hash_worktree_entry(&file_path, previous.is_chunked())?
                                    == previous.blob_id;
                            if !clean {
                                return Err(CoreError::DirtyWorktree(file));
                            }
                        }
                        None => return Err(CoreError::UntrackedConflict(file)),
                    }
                }
                profile::since(profile::CHECKOUT_DIRTY, dirty_start);
                Ok(())
            }
            Ok(_) => Err(CoreError::InvalidPath(entry.path.clone())),
            Err(error) if worktree::is_missing(&error) => Ok(()),
            Err(error) => Err(error.into()),
        }
    }

    // ----------------------------------------------------------------- reset

    pub fn reset_soft(&self, revision: &str) -> Result<(), CoreError> {
        self.reset(revision, false)
    }

    pub fn reset_mixed(&self, revision: &str) -> Result<(), CoreError> {
        self.reset(revision, true)
    }

    /// `reset --hard`: move HEAD, index and tracked worktree to `revision`.
    ///
    /// Untracked and ignored files are never touched. Tracked files that are
    /// dirty are overwritten (the mode is explicitly destructive). A merge in
    /// progress must be aborted first. A crash between the index write and the
    /// ref update leaves the old HEAD with a new worktree/index; `recover`
    /// discards the uncommitted index.next and a rerun completes the reset.
    pub fn reset_hard(&self, revision: &str) -> Result<(), CoreError> {
        self.with_line_tx(|tx| self.reset_hard_tx(tx, revision))
    }

    fn reset_hard_tx(&self, tx: &metro_vrw::Tx<'_>, revision: &str) -> Result<(), CoreError> {
        self.ensure_line_open()?;
        self.recover_locked(tx)?;
        if self.merge_state()?.is_some() {
            return Err(CoreError::Config(
                "merge in progress; run `metro merge --abort` before reset --hard".to_owned(),
            ));
        }
        let target = self.resolve_revision(revision)?;
        let commit = self.read_commit(target)?;
        let (entries, mounts) = flatten_tree_with_mounts(&self.store, commit.tree())?;
        let ref_state = self.ref_state()?;
        let next_generation = ref_state
            .generation
            .checked_add(1)
            .ok_or_else(|| CoreError::CorruptRef("generation overflow".to_owned()))?;
        let next_index =
            self.checkout_entries(&entries, self.line_id, target, next_generation, true)?;
        self.write_index_file_tx(tx, &next_index, &self.index_next_path())?;
        self.checkout_mounts(&mounts, true)?;
        self.write_ref_update_tx(tx, &self.refs, ref_state.generation, target.into())?;
        self.rename_index_file_tx(tx, &self.index_next_path(), &self.index_path())?;
        let _ = crate::audit::record_with(&self.metro_dir, "reset.hard", target, self.durability());
        Ok(())
    }

    fn reset(&self, revision: &str, rebuild: bool) -> Result<(), CoreError> {
        self.with_line_tx(|tx| self.reset_tx(tx, revision, rebuild))
    }

    fn reset_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        revision: &str,
        rebuild: bool,
    ) -> Result<(), CoreError> {
        self.ensure_line_open()?;
        self.recover_locked(tx)?;
        if self.merge_state()?.is_some() {
            return Err(CoreError::Config(
                "merge in progress; run `metro merge --abort` before reset".to_owned(),
            ));
        }
        let target = self.resolve_revision(revision)?;
        let target_commit = self.read_commit(target)?;
        let ref_state = self.ref_state()?;
        let entries = if rebuild {
            self.flatten_tree(target_commit.tree())?
        } else {
            self.read_index()?.entries().to_vec()
        };
        let next_generation = ref_state
            .generation
            .checked_add(1)
            .ok_or_else(|| CoreError::CorruptRef("generation overflow".to_owned()))?;
        let next_index = Index::new(self.line_id, target, next_generation, now_ns(), entries)?;
        self.write_index_file_tx(tx, &next_index, &self.index_next_path())?;
        self.write_ref_update_tx(tx, &self.refs, ref_state.generation, target.into())?;
        self.rename_index_file_tx(tx, &self.index_next_path(), &self.index_path())?;
        let _ = crate::audit::record_with(&self.metro_dir, "reset", target, self.durability());
        Ok(())
    }

    // ------------------------------------------------------------- recovery

    pub fn recover(&self) -> Result<(), CoreError> {
        self.with_repo_line_tx(|tx| {
            self.complete_pending_change()?;
            self.recover_locked(tx)
        })
    }

    /// Explicitly move the ref to a known-good commit, even when HEAD points
    /// at a missing object (unsafe power-loss recovery).
    ///
    /// The worktree is left untouched. Staged changes (the difference between
    /// the current index and the current HEAD) are carried over: modified and
    /// added paths keep their staged index entry, deleted paths stay deleted.
    /// When HEAD cannot be read (power loss) there is no staged base to
    /// compare against, so the index is rebuilt from the target tree alone.
    /// Use `recover --list` to find a readable commit.
    pub fn recover_to(&self, revision: &str) -> Result<ObjectId, CoreError> {
        self.with_repo_line_tx(|tx| {
            self.ensure_line_open()?;
            let target = self.resolve_revision(revision)?;
            let commit = match self.store.read(target)? {
                Object::Commit(commit) => commit,
                other => {
                    return Err(CoreError::InvalidRevision(format!(
                        "{revision} is a {:?}, not a commit",
                        other.object_type()
                    )))
                }
            };
            if commit.line_id() != self.line_id {
                return Err(CoreError::InvalidRevision(format!(
                    "{revision} belongs to another line; recover only within the current line"
                )));
            }
            // The ref itself may be truncated or missing after a power loss.
            // Recovery is explicit and holds the repo + line locks, so write the
            // repaired ref directly instead of CAS-ing against an unreadable one.
            let (previous_generation, current_head) = match self.refs.read() {
                Ok(Some(reference)) => (reference.generation, Some(reference.head)),
                Ok(None) | Err(CoreError::CorruptRef(_)) => (0, None),
                Err(error) => return Err(error),
            };
            // Capture the staged diff before the ref moves. Without a readable
            // HEAD (the unsafe case this command exists for) fall back to the
            // index base; if that is unreadable too, nothing can be classified
            // as staged and the index is rebuilt from the target tree.
            let index = match self.read_index() {
                Ok(index) if index.line_id == self.line_id => Some(index),
                _ => None,
            };
            let staged_base = current_head.unwrap_or_else(|| {
                index
                    .as_ref()
                    .map(|index| index.head)
                    .unwrap_or(ObjectId::ZERO)
            });
            let (staged_entries, staged_deleted) = match &index {
                Some(index) => match self.tree_entries_at(staged_base) {
                    Ok(head_entries) => staged_overlay(index, &head_entries),
                    Err(_) => (Vec::new(), Vec::new()),
                },
                None => (Vec::new(), Vec::new()),
            };
            let mut entries = self.tree_entries_typed(commit.tree_id())?;
            if !staged_entries.is_empty() || !staged_deleted.is_empty() {
                // Target tree, overlaid path by path with the staged state.
                let mut by_path: BTreeMap<String, IndexEntry> = entries
                    .into_iter()
                    .map(|entry| (entry.path.clone(), entry))
                    .collect();
                for entry in staged_entries {
                    by_path.insert(entry.path.clone(), entry);
                }
                for path in &staged_deleted {
                    by_path.remove(path);
                }
                entries = by_path.into_values().collect();
            }
            let next_generation = previous_generation.checked_add(1).unwrap_or(1).max(1);
            let next_index = Index::new(self.line_id, target, next_generation, now_ns(), entries)?;
            self.write_index_file_tx(tx, &next_index, &self.index_next_path())?;
            self.write_ref_record_tx(
                tx,
                &self.refs,
                Ref {
                    head: target,
                    generation: next_generation,
                },
            )?;
            self.rename_index_file_tx(tx, &self.index_next_path(), &self.index_path())?;
            let _ =
                crate::audit::record_with(&self.metro_dir, "recover.to", target, self.durability());
            Ok(target)
        })
    }

    /// Readable commits for the current line, newest first (recovery aid).
    ///
    /// This scans every object, so it is intentionally a recovery-only command.
    pub fn list_commit_summaries(&self, limit: usize) -> Result<Vec<CommitSummary>, CoreError> {
        let mut summaries = Vec::new();
        for id in self.store.list_object_ids()? {
            let Ok(object) = self.store.read(id) else {
                continue;
            };
            let Object::Commit(commit) = object else {
                continue;
            };
            if commit.line_id() != self.line_id {
                continue;
            }
            summaries.push(CommitSummary {
                id,
                timestamp_ns: commit.committer().timestamp_ns,
                tz_offset_min: commit.committer().tz_offset_min,
                author: commit.author().name.clone(),
                message: commit.message().lines().next().unwrap_or("").to_owned(),
            });
        }
        summaries.sort_by(|left, right| {
            right
                .timestamp_ns
                .cmp(&left.timestamp_ns)
                .then_with(|| left.id.cmp(&right.id))
        });
        summaries.truncate(limit);
        Ok(summaries)
    }

    pub fn fsck(&self) -> Result<crate::fsck::FsckReport, CoreError> {
        let start = profile::stamp();
        let mut report = crate::fsck::run(
            &self.store,
            &self.metro_dir,
            &self.root,
            self.line_id,
            self.config.max_path_bytes,
            self.config.max_object_size,
        )?;
        crate::fsck::add_pack_problems(&mut report, &self.store)?;
        self.add_signing_checks(&mut report, self.line_id)?;
        profile::since(profile::FSCK, start);
        Ok(report)
    }

    /// The inputs of the shared reachability analysis: every line, tag and
    /// tombstone. Both `fsck --all-lines` and `gc` build their keep-set from
    /// this (D19, BUG-0012).
    pub(crate) fn reachability_inputs(&self) -> Result<ReachabilityInputs, CoreError> {
        let mut lines = Vec::new();
        for meta in self.list_lines()? {
            let id = LineId::from_hex(&meta.id).map_err(|_| CoreError::InvalidLineId)?;
            lines.push((id, meta.name));
        }
        let tags = self.list_tags()?;
        let mut tombstones = Vec::new();
        for (id, tombstone) in self.lines.read_tombstones()?.lines {
            let head = ObjectId::from_hex(&tombstone.head)
                .map_err(|_| CoreError::CorruptRef(format!("invalid tombstone head for {id}")))?;
            tombstones.push((id, head));
        }
        let pins = self.pin_store().ids()?;
        let sessions = crate::addon_session::roots(&self.metro_dir)?;
        Ok((lines, tags, tombstones, pins, sessions))
    }

    // ---------------------------------------------------------------- pin

    pub fn pin_store(&self) -> crate::pin::PinStore {
        crate::pin::PinStore::new(&self.metro_dir)
    }

    /// Pin an object. Pins are immutable: the name must be unused.
    pub fn pin_add(&self, name: &str, revision: &str) -> Result<crate::pin::PinEntry, CoreError> {
        let _repo = self.repo_lock()?;
        let id = self.resolve_revision(revision)?;
        let object_type = self.store.object_type(id)?;
        let entry = self
            .pin_store()
            .add(name, id, crate::pin::kind_name(object_type))?;
        let _ = crate::audit::record_with(&self.metro_dir, "pin.add", id, self.durability());
        Ok(entry)
    }

    pub fn pin_remove(&self, name: &str) -> Result<(), CoreError> {
        let _repo = self.repo_lock()?;
        self.pin_store().remove(name)?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "pin.remove",
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(())
    }

    pub fn pin_list(&self) -> Result<Vec<(String, crate::pin::PinEntry)>, CoreError> {
        self.pin_store().list()
    }

    pub fn pin_show(&self, name: &str) -> Result<crate::pin::PinEntry, CoreError> {
        self.pin_store().get(name)
    }

    /// Objects present in the store but not reachable from any root. Detection
    /// only: deletion is `gc`. Missing/broken roots are an error (dangling
    /// references), not orphans.
    pub fn orphans(&self) -> Result<Vec<ObjectId>, CoreError> {
        let (lines, tags, tombstones, pins, sessions) = self.reachability_inputs()?;
        let inputs = crate::reachability::RootInputs {
            lines: &lines,
            tags: &tags,
            tombstones: &tombstones,
            pins: &pins,
            sessions: &sessions,
        };
        let analysis = crate::reachability::analyze(
            &self.store,
            &self.metro_dir,
            &inputs,
            self.config.max_path_bytes,
        );
        if !analysis.ok() {
            let first = analysis
                .errors
                .first()
                .map(|issue| issue.message.clone())
                .unwrap_or_default();
            return Err(CoreError::Config(format!(
                "cannot determine orphans: {first}"
            )));
        }
        let mut orphans = Vec::new();
        for id in self.store.list_object_ids()? {
            if !analysis.reachable.contains(&id) {
                orphans.push(id);
            }
        }
        Ok(orphans)
    }

    /// Key store rooted at this repository's `.metro/keys`.
    pub fn key_store(&self) -> crate::signing::KeyStore {
        crate::signing::KeyStore::new(&self.metro_dir)
    }

    /// Package verification and install registry (D23 P2).
    pub fn package_manager(&self) -> crate::package::PackageManager {
        crate::package::PackageManager::new(
            self.metro_dir.clone(),
            self.key_store(),
            self.lock_timeout,
        )
    }

    /// Verify a revision's signature and policy (`HEAD` by default).
    pub fn verify_commit(
        &self,
        revision: &str,
    ) -> Result<crate::signing::CommitVerification, CoreError> {
        let id = self.resolve_revision(revision)?;
        crate::signing::verify_commit(&self.store, &self.key_store(), &self.root, id)
    }

    /// Verify `HEAD`, or the whole first-parent history when `all` is set.
    pub fn verify_history(
        &self,
        all: bool,
    ) -> Result<Vec<crate::signing::CommitVerification>, CoreError> {
        let head = self.head()?;
        if head.is_zero() {
            return Ok(Vec::new());
        }
        crate::signing::verify_history(&self.store, &self.key_store(), &self.root, head, all)
    }

    /// `owners.toml` / `policy.toml` from the repository root.
    pub fn policy(&self) -> Result<crate::signing::Policy, CoreError> {
        crate::signing::load_policy(&self.root)
    }

    /// Report signature and policy problems for one line's HEAD.
    fn add_signing_checks(
        &self,
        report: &mut crate::fsck::FsckReport,
        line: LineId,
    ) -> Result<(), CoreError> {
        let reference = match RefStore::new(&self.metro_dir, line).read()? {
            Some(reference) if !reference.head.is_zero() => reference,
            _ => return Ok(()),
        };
        let policy = self.policy()?;
        let verdict = match crate::signing::verify_commit(
            &self.store,
            &self.key_store(),
            &self.root,
            reference.head,
        ) {
            Ok(verdict) => verdict,
            // A missing / non-commit HEAD is already reported by the structural
            // checks; keep the signature check best effort.
            Err(error) => {
                report.error("signature", error.to_string());
                return Ok(());
            }
        };
        if let Some(error) = &verdict.error {
            report.error("signature", format!("commit {}: {error}", verdict.commit));
        } else if verdict.unknown_key {
            report.warn(format!(
                "commit {}: signature key is not known locally",
                verdict.commit
            ));
        }
        for violation in &verdict.violations {
            if verdict.unknown_key {
                continue;
            }
            if policy.is_strict() {
                report.error("policy", format!("commit {}: {violation}", verdict.commit));
            } else {
                report.warn(format!("commit {}: {violation}", verdict.commit));
            }
        }
        if !verdict.signed && !policy.require_signature {
            report.warn(format!("commit {}: unsigned commit (v1)", verdict.commit));
        }
        Ok(())
    }

    /// Check every line, tag, tombstone and pin in the repository.
    pub fn fsck_all_lines(&self) -> Result<crate::fsck::FsckReport, CoreError> {
        let (lines, tags, tombstones, pins, sessions) = self.reachability_inputs()?;
        let start = profile::stamp();
        let inputs = crate::reachability::RootInputs {
            lines: &lines,
            tags: &tags,
            tombstones: &tombstones,
            pins: &pins,
            sessions: &sessions,
        };
        let report = crate::fsck::run_all(
            &self.store,
            &self.metro_dir,
            &self.root,
            &inputs,
            self.config.max_path_bytes,
            self.config.max_object_size,
        )?;
        let mut report = report;
        for (id, _) in &lines {
            self.add_signing_checks(&mut report, *id)?;
        }
        profile::since(profile::FSCK, start);
        Ok(report)
    }

    /// Bump the repository format to v2 (Mount / sideline support). Trees are
    /// versioned per object, so existing v1 trees stay readable.
    pub fn migrate_format(&mut self) -> Result<u32, CoreError> {
        let _repo = self.repo_lock()?;
        if self.config.format_version >= crate::config::CONFIG_FORMAT_VERSION_V2 {
            return Ok(self.config.format_version);
        }
        self.config.format_version = crate::config::CONFIG_FORMAT_VERSION_V2;
        self.config.save(&self.metro_dir.join("config.toml"))?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "format.migrate",
            ObjectId::ZERO,
            self.durability(),
        );
        Ok(self.config.format_version)
    }

    /// Delete objects that are not reachable from any line, tag or tombstone
    /// (D14-G8 / D19).
    ///
    /// 1. `fsck --all-lines` must be clean and the shared reachability analysis
    ///    must have no errors (fail closed),
    /// 2. loose unreachable objects are unlinked,
    /// 3. if packed objects are unreachable, every pack is verified, a new pack
    ///    with only reachable objects is published, its objects are re-read and
    ///    hash-verified, and only then are the old packs retired,
    /// 4. an empty reachable-packed set retires all packs without writing one,
    /// 5. unreachable loose objects are removed last.
    ///
    /// A crash before publishing leaves the old state intact; a crash between
    /// publish and retire leaves duplicate packs, which reads dedupe and a
    /// rerun retires.
    ///
    /// This is the pre-v1.1 entry point: `dry_run == false` deletes every
    /// unreachable object (no grace). Use [`Self::gc_with_options`] for the
    /// report-only / grace behaviour of `metro gc`.
    pub fn gc(&self, dry_run: bool) -> Result<GcReport, CoreError> {
        self.gc_with_options(GcOptions {
            prune: !dry_run,
            grace_days: 0,
            now_ns: now_ns(),
            force: true,
        })
    }

    /// Reachability sweep with explicit prune / grace options.
    ///
    /// With `prune == false` nothing is deleted (the v1.1 default). With
    /// `prune == true` and no `force`, an unreachable loose object is kept
    /// while its file mtime is inside the grace window; unreachable packed
    /// objects are kept while the newest pack file is inside the window
    /// (coarse on purpose: a freshly written pack keeps its unreachable
    /// objects until the whole pack ages).
    pub fn gc_with_options(&self, options: GcOptions) -> Result<GcReport, CoreError> {
        let _repo = self.repo_lock()?;
        // Fail closed while an addon session holds the shared read lease
        // (M-1 / M-2). Taking this before the line locks keeps the order
        // repo -> addons -> lines consistent with `addon run`.
        let _sessions = crate::addon_session::lock_for_gc(&self.metro_dir, self.lock_timeout)?;
        let _locks = self.lock_all_lines()?;
        let check = self.fsck_all_lines()?;
        if !check.ok() {
            return Err(CoreError::Config(
                "gc refused: fsck reports errors".to_owned(),
            ));
        }
        let (lines, tags, tombstones, pins, sessions) = self.reachability_inputs()?;
        let inputs = crate::reachability::RootInputs {
            lines: &lines,
            tags: &tags,
            tombstones: &tombstones,
            pins: &pins,
            sessions: &sessions,
        };
        let analysis = crate::reachability::analyze(
            &self.store,
            &self.metro_dir,
            &inputs,
            self.config.max_path_bytes,
        );
        if !analysis.ok() {
            let first = analysis
                .errors
                .first()
                .map(|issue| issue.message.clone())
                .unwrap_or_default();
            return Err(CoreError::Config(format!(
                "gc refused: reachability is incomplete: {first}"
            )));
        }
        // With the exclusive session lock held, every marker still present is
        // from a crashed session; its head was added above as a root, so this
        // GC keeps it and the next one may collect it.
        let pruned = crate::addon_session::prune_stale(&self.metro_dir)?;
        if pruned > 0 {
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "addon.session.prune",
                ObjectId::ZERO,
                self.durability(),
            );
        }
        let reachable = analysis.reachable;

        let all = self.store.list_object_ids()?;
        let loose = self.store.list_loose_object_ids()?;
        let packed = self.store.packed_ids()?;
        let mut reachable_loose = 0;
        let mut loose_unreachable = Vec::new();
        for id in &loose {
            if reachable.contains(id) {
                reachable_loose += 1;
            } else {
                loose_unreachable.push(*id);
            }
        }
        let mut reachable_packed = 0;
        let mut packed_unreachable = Vec::new();
        for id in &packed {
            if reachable.contains(id) {
                reachable_packed += 1;
            } else {
                packed_unreachable.push(*id);
            }
        }
        let unreachable: Vec<ObjectId> = all
            .into_iter()
            .filter(|id| !reachable.contains(id))
            .collect();
        let packs_before = self.store.pack_summary()?.0;

        // Grace (v1.1): with a prune run and no --force, unreachable objects
        // younger than the window are not candidates. Loose objects use their
        // own file mtime; packed objects use the newest pack file mtime
        // (coarse: a young pack protects every unreachable object in the
        // repository, which is conservative and never deletes a young object).
        let grace_cutoff_ns = if options.prune && !options.force && options.grace_days > 0 {
            let span_ns = (i128::from(options.grace_days) * 86_400 * 1_000_000_000)
                .min(i128::from(i64::MAX)) as i64;
            Some(options.now_ns.saturating_sub(span_ns))
        } else {
            None
        };
        let mut kept_loose = 0;
        let mut loose_prunable = Vec::with_capacity(loose_unreachable.len());
        for id in &loose_unreachable {
            if let Some(cutoff) = grace_cutoff_ns {
                let mtime = fs::metadata(self.store.object_path(*id))
                    .ok()
                    .and_then(|metadata| metadata.modified().ok())
                    .map(system_time_ns);
                if let Some(mtime) = mtime {
                    if mtime >= cutoff {
                        kept_loose += 1;
                        continue;
                    }
                }
            }
            loose_prunable.push(*id);
        }
        let mut kept_packed = 0;
        let mut packed_prunable = packed_unreachable.clone();
        if let Some(cutoff) = grace_cutoff_ns {
            if !packed_prunable.is_empty() {
                let newest = self.newest_pack_mtime_ns();
                if newest.is_some_and(|mtime| mtime >= cutoff) {
                    kept_packed = packed_prunable.len();
                    packed_prunable.clear();
                }
            }
        }

        let mut report = GcReport {
            scanned: unreachable.len() + reachable_loose + reachable_packed,
            reachable: reachable.len(),
            reachable_loose,
            reachable_packed,
            unreachable: unreachable.clone(),
            loose_unreachable: loose_unreachable.len(),
            packed_unreachable: packed_unreachable.len(),
            removed: 0,
            removed_loose: 0,
            removed_packed: 0,
            repacked_objects: 0,
            packs_before,
            // In a report-only run this is the plan: repacking (or the empty
            // case) retires every pack that exists now.
            retired_packs: if !packed_prunable.is_empty() {
                packs_before
            } else {
                0
            },
            dry_run: !options.prune,
            pruned: options.prune,
            grace_days: options.grace_days,
            force: options.force,
            kept_loose,
            kept_packed,
        };
        if !options.prune {
            return Ok(report);
        }

        // (3)/(4): drop unreachable objects from the packs by republishing the
        // reachable subset. Never touch packs when nothing packed is
        // unreachable (objects kept by the grace window stay in their packs).
        if !packed_prunable.is_empty() {
            // Delta hints read commits and trees through the store, so they
            // must be collected before the exclusive pack lock is taken.
            self.store.drop_packs();
            let (expected, delta, hints) = {
                let (packed_ids, uses_delta) = self.store.pack_inventory()?;
                let expected: Vec<ObjectId> = packed_ids
                    .into_iter()
                    .filter(|id| reachable.contains(id))
                    .collect();
                let hints = if uses_delta && !expected.is_empty() {
                    Some(self.delta_path_hints(&expected)?)
                } else {
                    None
                };
                (expected, uses_delta, hints)
            };
            self.store.drop_packs();
            let _maintenance = self.store.lock_packs_exclusive(self.lock_timeout)?;
            let packs = self.store.load_packs_unlocked()?;
            let problems = packs.verify();
            if let Some(problem) = problems.first() {
                return Err(CoreError::Config(format!(
                    "gc refused: corrupt pack: {problem}"
                )));
            }
            let old_files = packs.pack_files();
            let mut new_pack: Option<PathBuf> = None;
            if !expected.is_empty() {
                let written = {
                    let source = metro_vrw::pack::PackSetSource::from_ids(&packs, expected.clone());
                    metro_vrw::pack::write_pack_from_hinted(
                        &self.store.packs_dir(),
                        &source,
                        metro_vrw::pack::PackWriteOptions {
                            workers: self.pack_workers(),
                            delta,
                            // Re-read every entry after publishing: the new pack
                            // must be provably readable before anything is
                            // retired.
                            verify_entries: true,
                            ..Default::default()
                        },
                        hints.as_ref(),
                    )?
                };
                if written.objects != expected.len() {
                    return Err(CoreError::Config(format!(
                        "gc refused: repack wrote {} of {} objects",
                        written.objects,
                        expected.len()
                    )));
                }
                let verify = (|| -> Result<(), CoreError> {
                    // (6f) Read every expected object through the published pack
                    // and verify its content hash.
                    self.store.drop_packs();
                    let refreshed = self.store.load_packs_unlocked()?;
                    for id in &expected {
                        let bytes = match refreshed.read(*id)? {
                            Some(bytes) => bytes,
                            None => {
                                return Err(CoreError::Config(format!(
                                    "gc refused: repack lost {id}"
                                )))
                            }
                        };
                        self.store.verify_stored(*id, &bytes)?;
                    }
                    Ok(())
                })();
                if let Err(error) = verify {
                    // Never leave a pack that failed verification behind: it
                    // would shadow the good copy and make every later gc fail.
                    self.store.drop_packs();
                    let _ = metro_vrw::remove_file(&written.pack_path);
                    let _ = metro_vrw::remove_file(&written.index_path);
                    self.store.drop_packs();
                    return Err(error);
                }
                report.repacked_objects = written.objects;
                new_pack = Some(written.pack_path.clone());
            }

            // (6g) Retire the old packs, keeping the one we just published.
            let mut retired = 0;
            let mut dirs_to_sync: BTreeSet<PathBuf> = BTreeSet::new();
            for (pack_path, index_path) in old_files {
                if new_pack.as_ref() == Some(&pack_path) {
                    continue;
                }
                for path in [&pack_path, &index_path] {
                    match remove_file_with_retry(path)? {
                        RemoveOutcome::Removed => {
                            if let Some(parent) = path.parent() {
                                dirs_to_sync.insert(parent.to_path_buf());
                            }
                        }
                        RemoveOutcome::Missing | RemoveOutcome::Busy => {}
                    }
                }
                if !pack_path.exists() {
                    retired += 1;
                }
            }
            for dir in dirs_to_sync {
                metro_vrw::fsync_directory(&dir)?;
            }
            self.store.drop_packs();
            report.removed_packed = packed_prunable.len();
            report.retired_packs = retired;
        }

        // (5) Loose unreachable objects are removed after the packs. Missing
        // files are ignored, busy files stay for the next run.
        for id in &loose_prunable {
            let path = self.store.object_path(*id);
            match fs::remove_file(&path) {
                Ok(()) => report.removed_loose += 1,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }
        report.removed = report.removed_loose;
        if report.removed_loose > 0 || report.removed_packed > 0 {
            let _ =
                crate::audit::record_with(&self.metro_dir, "gc", ObjectId::ZERO, self.durability());
        }
        Ok(report)
    }

    /// Delete unreachable objects from every registered sideline store
    /// (docs/LINES.md §7, v1.2).
    ///
    /// Each sideline is an independent repository: its keep-set is built from
    /// the same roots as that repository's own `gc` (line refs, index, tags,
    /// tombstones, pins). Sideline stores are caches, so the sweep has no grace
    /// window. The parent repository and the central backup packs are never
    /// touched.
    pub fn gc_sidelines(&self, dry_run: bool) -> Result<SidelineGcReport, CoreError> {
        let _repo = self.repo_lock()?;
        let registry = Sidelines::read(&self.metro_dir)?;
        let mut sidelines = Vec::with_capacity(registry.sidelines.len());
        let mut removed = 0usize;
        for entry in registry.sidelines.into_values() {
            let root = worktree::safe_worktree_path(&self.root, &entry.path)?;
            if !root.join(sideline::SIDELINE_DIR).is_dir() {
                return Err(CoreError::SidelineNotFound(entry.path));
            }
            let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?
                .with_lock_timeout(self.lock_timeout);
            // `gc` with no grace: `gc(true)` reports, `gc(false)` deletes every
            // unreachable loose or packed object.
            let report = nested.gc(dry_run)?;
            let removed_loose = report.removed_loose;
            let removed_packed = report.removed_packed;
            let entry_removed = removed_loose + removed_packed;
            removed += entry_removed;
            sidelines.push(SidelineGcEntry {
                id: entry.id,
                path: entry.path,
                reachable: report.reachable,
                unreachable: report.unreachable,
                loose_unreachable: report.loose_unreachable,
                packed_unreachable: report.packed_unreachable,
                removed: entry_removed,
                removed_loose,
                removed_packed,
            });
        }
        Ok(SidelineGcReport {
            sidelines,
            removed,
            dry_run,
        })
    }

    /// Newest `pack-*.pack` mtime (ns), used by the coarse grace rule for
    /// packed objects. `None` when there are no packs or they cannot be
    /// stat-ed (then nothing packed is treated as young).
    fn newest_pack_mtime_ns(&self) -> Option<i64> {
        let mut newest: Option<i64> = None;
        let dir = self.store.packs_dir();
        for entry in fs::read_dir(&dir).ok()? {
            let Ok(entry) = entry else { continue };
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if !(name.starts_with("pack-") && name.ends_with(".pack")) {
                continue;
            }
            let Ok(modified) = entry.metadata().and_then(|metadata| metadata.modified()) else {
                continue;
            };
            let mtime = system_time_ns(modified);
            newest = Some(newest.map_or(mtime, |current: i64| current.max(mtime)));
        }
        newest
    }

    /// Path keys for delta base selection: blobs committed at the same path
    /// share a key, so the writer pairs successive versions of one file
    /// instead of guessing from sizes alone.
    ///
    /// Sources, newest first: the current index (covers staged blobs), then
    /// the first-parent history of every line. The walk stops as soon as every
    /// wanted blob has a key, and is capped per line so `gc --pack --delta`
    /// stays bounded on long histories. Hints only affect compression ratios.
    fn delta_path_hints(
        &self,
        wanted: &[ObjectId],
    ) -> Result<metro_vrw::pack::DeltaHints, CoreError> {
        const DELTA_HINT_COMMITS: usize = 512;
        let mut hints = metro_vrw::pack::DeltaHints::new();
        let mut remaining: BTreeSet<ObjectId> = wanted.iter().copied().collect();
        if remaining.is_empty() {
            return Ok(hints);
        }
        if let Ok(index) = self.read_index() {
            for entry in index.entries() {
                if remaining.remove(&entry.blob_id) {
                    hints.insert(entry.blob_id, delta_path_key(&entry.path));
                }
            }
        }
        if remaining.is_empty() {
            return Ok(hints);
        }
        for meta in self.list_lines()? {
            let Ok(line) = LineId::from_hex(&meta.id) else {
                continue;
            };
            let Ok(mut cursor) = self.line_head(line) else {
                continue;
            };
            for _ in 0..DELTA_HINT_COMMITS {
                if cursor.is_zero() || remaining.is_empty() {
                    break;
                }
                let Ok(commit) = self.read_commit(cursor) else {
                    break;
                };
                let Ok(entries) = self.flatten_tree(commit.tree()) else {
                    break;
                };
                for entry in entries {
                    if remaining.remove(&entry.blob_id) {
                        hints.insert(entry.blob_id, delta_path_key(&entry.path));
                    }
                }
                cursor = commit.parents().first().copied().unwrap_or(ObjectId::ZERO);
            }
            if remaining.is_empty() {
                break;
            }
        }
        Ok(hints)
    }

    /// Pack every loose object into one pack (D14, `gc --pack`).
    ///
    /// Loose objects are kept: reads still prefer them, and deletion is a later
    /// phase. The repository-wide lock excludes `gc` (which deletes objects)
    /// while leaving normal `add` / `commit` (line lock) unaffected.
    pub fn pack_all(&self, dry_run: bool) -> Result<PackReport, CoreError> {
        self.pack_all_with_delta(dry_run, false)
    }

    /// `gc --pack --delta`: write pack v2 and try zstd-dictionary deltas.
    pub fn pack_all_with_delta(&self, dry_run: bool, delta: bool) -> Result<PackReport, CoreError> {
        let _repo = self.repo_lock()?;
        let _locks = self.lock_all_lines()?;
        let loose = self.store.list_loose_object_ids()?;
        let loose_objects = loose.len();
        // Objects already in a pack are not copied again: `gc --pack` is
        // incremental and idempotent.
        let mut ids = Vec::with_capacity(loose.len());
        for id in loose {
            if !self.store.contains_packed(id)? {
                ids.push(id);
            }
        }
        if dry_run || ids.is_empty() {
            return Ok(PackReport {
                loose_objects,
                packed_objects: 0,
                pack_id: String::new(),
                pack_bytes: 0,
                index_bytes: 0,
                dry_run,
                delta,
            });
        }
        let store = &self.store;
        let source = metro_vrw::pack::LooseSource::new(store, ids.clone());
        let hints = if delta {
            Some(self.delta_path_hints(&ids)?)
        } else {
            None
        };
        let written = metro_vrw::pack::write_pack_from_hinted(
            &self.store.packs_dir(),
            &source,
            metro_vrw::pack::PackWriteOptions {
                workers: self.pack_workers(),
                delta,
                ..Default::default()
            },
            hints.as_ref(),
        )?;
        self.store.reload_packs()?;
        let _ =
            crate::audit::record_with(&self.metro_dir, "pack", ObjectId::ZERO, self.durability());
        Ok(PackReport {
            loose_objects,
            packed_objects: written.objects,
            pack_id: written.id,
            pack_bytes: written.pack_bytes,
            index_bytes: written.index_bytes,
            dry_run,
            delta,
        })
    }

    /// Workers for pack building. `METRO_PACK_WORKERS` overrides the add
    /// setting, so `gc` can be tuned separately from `add`.
    fn pack_workers(&self) -> usize {
        if let Ok(value) = std::env::var("METRO_PACK_WORKERS") {
            if let Ok(workers) = value.parse::<usize>() {
                if (1..=64).contains(&workers) {
                    return workers;
                }
            }
        }
        self.worker_count()
    }

    /// Merge every pack into a single pack, removing duplicates (D14-G5/G6).
    ///
    /// 1. take the exclusive pack lock (no reader may hold a pack open),
    /// 2. verify every existing pack end to end  Enever compact corrupt data,
    /// 3. write the union of object ids into a new pack and publish it,
    /// 4. delete the old packs and indexes, then fsync `packs/`.
    ///
    /// A crash between (3) and (4) leaves duplicate packs, which reads dedupe;
    /// running it again finishes the retirement. Idempotent.
    ///
    /// The rewritten pack keeps v2 deltas when any input pack used them, so a
    /// `gc --pack --delta` user does not lose the format on the next compact.
    pub fn compact_packs(&self, dry_run: bool) -> Result<CompactReport, CoreError> {
        self.compact_packs_with_delta(dry_run, DeltaMode::Preserve)
    }

    /// [`compact_packs`](Self::compact_packs) with an explicit delta mode:
    /// `gc --compact --delta` (force v2) or `gc --compact --no-delta` (force
    /// v1).
    pub fn compact_packs_with_delta(
        &self,
        dry_run: bool,
        delta: DeltaMode,
    ) -> Result<CompactReport, CoreError> {
        let _repo = self.repo_lock()?;
        let _locks = self.lock_all_lines()?;
        self.store.drop_packs();
        // Collect the input ids and delta hints with the shared pack lock, and
        // release it before taking the exclusive one. Hint collection reads
        // commits and trees through the store; doing that while holding the
        // exclusive pack lock would block on its own pack lock.
        let (input_ids, input_uses_delta) = self.store.pack_inventory()?;
        let delta = delta.resolve(input_uses_delta);
        let hints = if delta && !dry_run && !input_ids.is_empty() {
            Some(self.delta_path_hints(&input_ids)?)
        } else {
            None
        };
        self.store.drop_packs();
        let _maintenance = self.store.lock_packs_exclusive(self.lock_timeout)?;
        let packs = self.store.load_packs_unlocked()?;

        let old_packs = packs.pack_count();
        let entries_before: usize = packs.entries().len();
        let objects_before = packs.object_count();
        let bytes_before = packs.total_bytes();
        let mut report = CompactReport {
            old_packs,
            objects_before,
            objects_after: 0,
            removed_duplicates: 0,
            retired: 0,
            pack_id: String::new(),
            pack_bytes: 0,
            index_bytes: 0,
            bytes_before,
            delta,
            dry_run,
        };
        // Refuse to compact anything that does not verify: a corrupt pack must
        // be reported by fsck, not silently dropped from the new pack. This
        // runs before the "nothing to do" check because an unloadable pack
        // must not be mistaken for "no packs".
        let problems = packs.verify();
        if let Some(problem) = problems.first() {
            return Err(CoreError::Config(format!(
                "gc --compact refused: {problem}"
            )));
        }
        if old_packs < 2 {
            return Ok(report);
        }
        if dry_run {
            report.objects_after = objects_before;
            report.removed_duplicates = entries_before.saturating_sub(objects_before);
            return Ok(report);
        }

        let old_files = packs.pack_files();
        let source = metro_vrw::pack::PackSetSource::new(&packs);
        let written = metro_vrw::pack::write_pack_from_hinted(
            &self.store.packs_dir(),
            &source,
            metro_vrw::pack::PackWriteOptions {
                workers: self.pack_workers(),
                delta,
                verify_entries: true,
                ..Default::default()
            },
            hints.as_ref(),
        )?;

        // Read every object back through the new pack and verify its hash
        // before any old pack is retired. Without this, a corrupt source pack
        // (or index) could be dropped after being copied incorrectly.
        let expected: Vec<ObjectId> = packs.ids().collect();
        let published_before = old_files
            .iter()
            .any(|(pack_path, _)| pack_path == &written.pack_path);
        let verified = (|| -> Result<(), CoreError> {
            self.store.drop_packs();
            let refreshed = self.store.load_packs_unlocked()?;
            for id in &expected {
                let bytes = refreshed
                    .read(*id)?
                    .ok_or_else(|| CoreError::Config(format!("compact lost {id}")))?;
                self.store.verify_stored(*id, &bytes)?;
            }
            Ok(())
        })();
        if let Err(error) = verified {
            self.store.drop_packs();
            if !published_before {
                let _ = metro_vrw::remove_file(&written.pack_path);
                let _ = metro_vrw::remove_file(&written.index_path);
            }
            self.store.drop_packs();
            return Err(error);
        }
        self.store.drop_packs();

        // Retire the old packs, except the one we just (re)published.
        let mut retired = 0;
        let mut dirs_to_sync: BTreeSet<PathBuf> = BTreeSet::new();
        for (pack_path, index_path) in old_files {
            if pack_path == written.pack_path {
                continue;
            }
            for path in [pack_path, index_path] {
                match remove_file_with_retry(&path)? {
                    RemoveOutcome::Removed => {
                        retired += 1;
                        if let Some(parent) = path.parent() {
                            dirs_to_sync.insert(parent.to_path_buf());
                        }
                    }
                    RemoveOutcome::Missing | RemoveOutcome::Busy => {}
                }
            }
        }
        for dir in dirs_to_sync {
            metro_vrw::fsync_directory(&dir)?;
        }
        self.store.drop_packs();
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "compact",
            ObjectId::ZERO,
            self.durability(),
        );

        report.objects_after = written.objects;
        report.removed_duplicates = entries_before.saturating_sub(written.objects);
        report.retired = retired;
        report.pack_id = written.id;
        report.pack_bytes = written.pack_bytes;
        report.index_bytes = written.index_bytes;
        Ok(report)
    }

    /// Take every line lock (in id order) after the repository-wide lock.
    /// Holders are serialized against `gc` / `gc --pack` / `recover`.
    fn lock_all_lines(&self) -> Result<metro_vrw::HeldLocks, CoreError> {
        let mut metas = self.list_lines()?;
        metas.sort_by(|left, right| left.id.cmp(&right.id));
        let mut ids = Vec::with_capacity(metas.len());
        for meta in &metas {
            ids.push(LineId::from_hex(&meta.id).map_err(|_| CoreError::InvalidLineId)?);
        }
        Ok(self.vrw.lock_lines(&ids)?)
    }

    /// Delete loose copies of objects that are verified to exist in a pack
    /// (D14-F, `gc --prune-packed`).
    ///
    /// This is deliberately *not* reachability-aware: an unreachable object
    /// that is packed can lose its loose duplicate. Removing unreachable objects
    /// is a different operation (`gc`).
    ///
    /// Safety rules (all must hold per object):
    /// 1. the pack and its index were validated at load,
    /// 2. the pack index lists the object,
    /// 3. the packed bytes hash to the object id,
    /// 4. no reader holds the shared pack lock (we hold it exclusively).
    ///
    /// Idempotent and restartable: a crash halfway through leaves the remaining
    /// loose duplicates in place (the pack already has every object).
    pub fn prune_packed(&self, dry_run: bool) -> Result<PrunePackedReport, CoreError> {
        let _repo = self.repo_lock()?;
        let _locks = self.lock_all_lines()?;
        // Our cached read-only pack set holds a shared lock that would block
        // the exclusive maintenance lock in this process.
        self.store.drop_packs();
        let _maintenance = self.store.lock_packs_exclusive(self.lock_timeout)?;
        // The caller already holds the exclusive lock, so load without a shared
        // one (taking both would deadlock on flock).
        let packs = self.store.load_packs_unlocked()?;
        // The loose copies are about to become the only duplicate, so the pack
        // and index must be durable, not just readable.
        metro_vrw::pack::sync_packs(&packs)?;

        let loose = self.store.list_loose_object_ids()?;
        let loose_objects = loose.len();
        let candidates: Vec<ObjectId> =
            loose.into_iter().filter(|id| packs.contains(*id)).collect();
        let mut report = PrunePackedReport {
            loose_objects,
            candidates: candidates.len(),
            removed: 0,
            unverified: Vec::new(),
            busy: Vec::new(),
            dry_run,
        };
        if dry_run {
            return Ok(report);
        }

        let mut touched: BTreeSet<PathBuf> = BTreeSet::new();
        // Group candidates by fanout directory so deletion can run in parallel
        // across directories (one unlink stream per directory, one fsync each).
        let mut by_dir: BTreeMap<PathBuf, Vec<(ObjectId, PathBuf)>> = BTreeMap::new();
        for id in candidates {
            let bytes = match packs.read(id) {
                Ok(Some(bytes)) => bytes,
                // Unreadable packs prove nothing: keep the loose copy and let
                // fsck report the pack.
                Ok(None) | Err(_) => {
                    report.unverified.push(id);
                    continue;
                }
            };
            if self.store.verify_stored(id, &bytes).is_err() {
                report.unverified.push(id);
                continue;
            }
            let path = self.store.object_path(id);
            if let Some(parent) = path.parent() {
                by_dir
                    .entry(parent.to_path_buf())
                    .or_default()
                    .push((id, path));
            }
        }

        let groups: Vec<(PathBuf, Vec<(ObjectId, PathBuf)>)> = by_dir.into_iter().collect();
        let workers = self.pack_workers().clamp(1, 64).min(groups.len().max(1));
        let mut totals: Vec<(usize, Vec<ObjectId>, PathBuf)> = Vec::new();
        if workers <= 1 {
            for (dir, files) in &groups {
                let (removed, busy) = remove_loose_group(files)?;
                totals.push((removed, busy, dir.clone()));
            }
        } else {
            let chunk = groups.len().div_ceil(workers).max(1);
            let mut collected: Vec<(usize, Vec<ObjectId>, PathBuf)> = Vec::new();
            let mut error: Option<CoreError> = None;
            std::thread::scope(|scope| {
                let mut handles = Vec::new();
                for slice in groups.chunks(chunk) {
                    handles.push(scope.spawn(
                        move || -> Result<Vec<(usize, Vec<ObjectId>, PathBuf)>, CoreError> {
                            let mut out = Vec::with_capacity(slice.len());
                            for (dir, files) in slice {
                                let (removed, busy) = remove_loose_group(files)?;
                                out.push((removed, busy, dir.clone()));
                            }
                            Ok(out)
                        },
                    ));
                }
                for handle in handles {
                    match handle.join() {
                        Ok(Ok(value)) => collected.extend(value),
                        Ok(Err(found)) => {
                            if error.is_none() {
                                error = Some(found);
                            }
                        }
                        Err(_) => {
                            if error.is_none() {
                                error = Some(CoreError::Config(
                                    "prune worker thread panicked".to_owned(),
                                ));
                            }
                        }
                    }
                }
            });
            if let Some(error) = error {
                return Err(error);
            }
            totals = collected;
        }
        for (removed, busy, dir) in totals {
            report.removed += removed;
            report.busy.extend(busy);
            if removed > 0 {
                touched.insert(dir);
            }
        }
        for dir in touched {
            metro_vrw::fsync_directory(&dir)?;
        }
        if report.removed > 0 {
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "prune-packed",
                ObjectId::ZERO,
                self.durability(),
            );
        }
        Ok(report)
    }

    /// Rebuild the index from the current ref head. Staged changes are lost.
    /// Migrate the index to the v2 format (M-21).
    ///
    /// v1 `head` was overwritten on every save, so its base cannot be proven.
    /// Migration therefore backs up the old file and rebuilds the index from
    /// the current HEAD. A corrupt index needs `force`.
    pub fn migrate_index(&self, force: bool) -> Result<IndexMigration, CoreError> {
        self.with_line_tx(|tx| {
            let path = self.index_path();
            let bytes = if path.is_file() {
                Some(fs::read(&path)?)
            } else {
                None
            };
            let mut assumed = false;
            if let Some(bytes) = &bytes {
                match Index::decode(bytes, self.line_id) {
                    Ok(index) if !index.base_assumed => {
                        // Already v2 with a proven base: do not discard staged
                        // entries by rebuilding.
                        return Ok(IndexMigration {
                            backed_up: false,
                            entries: index.entries().len(),
                            base_assumed: false,
                        });
                    }
                    Ok(_) => assumed = true,
                    Err(CoreError::CorruptIndex(message)) => {
                        if !force {
                            return Err(CoreError::RecoveryRequired(format!(
                                "index is corrupt ({message}); run `metro index migrate --force` to rebuild from HEAD"
                            )));
                        }
                        assumed = true;
                    }
                    Err(error) => return Err(error),
                }
            }

            if let Some(bytes) = &bytes {
                let backup = path.with_extension("v1.bak");
                metro_vrw::write_internal_file(&backup, bytes)?;
            }
            let ref_state = self.ref_state()?;
            let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
            self.write_index_file_tx(tx, &rebuilt, &self.index_path())?;
            Ok(IndexMigration {
                backed_up: bytes.is_some(),
                entries: rebuilt.entries().len(),
                base_assumed: assumed,
            })
        })
    }

    pub fn rebuild_index_from_head(&self) -> Result<(), CoreError> {
        self.with_line_tx(|tx| {
            let ref_state = self.ref_state()?;
            remove_if_exists(&self.index_next_path())?;
            let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
            self.write_index_file_tx(tx, &rebuilt, &self.index_path())?;
            Ok(())
        })
    }

    /// Rebase the index onto the current ref head (non-destructive).
    ///
    /// Three-way merge of `base` (`index.head`), `ours` (index entries) and
    /// `theirs` (ref head tree). Paths changed on both sides are conflicts;
    /// by default nothing is written. `--ours` / `--theirs` resolve them.
    ///
    /// The worktree is updated only where the file still matches the old index
    /// (no unstaged edits), so local edits and untracked files are never
    /// overwritten. Sparse views are respected.
    pub fn rebase_index(
        &self,
        options: IndexRebaseOptions,
    ) -> Result<IndexRebaseReport, CoreError> {
        self.with_line_tx(|tx| self.rebase_index_tx(tx, &options))
    }

    fn rebase_index_tx(
        &self,
        tx: &metro_vrw::Tx<'_>,
        options: &IndexRebaseOptions,
    ) -> Result<IndexRebaseReport, CoreError> {
        self.ensure_line_open()?;
        // `RebaseRequired` is the expected precondition. A pending `index.next`
        // or a missing index is recovered by `recover_locked` first.
        match self.recover_locked(tx) {
            Ok(()) | Err(CoreError::RebaseRequired(_)) => {}
            Err(error) => return Err(error),
        }
        let ref_state = self.ref_state()?;
        let index = self.read_index()?;

        if options.discard_staged {
            if options.from.is_some() || options.strategy != IndexRebaseStrategy::Abort {
                return Err(CoreError::Config(
                    "`--discard-staged` cannot be combined with `--from` or `--ours`/`--theirs`"
                        .to_owned(),
                ));
            }
            let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
            self.write_index_file_tx(tx, &rebuilt, &self.index_path())?;
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "index.rebase.discard",
                ref_state.head,
                self.durability(),
            );
            return Ok(IndexRebaseReport {
                base: index.head,
                head: ref_state.head,
                entries: rebuilt.entries().len(),
                staged: 0,
                conflicts: Vec::new(),
                resolution: None,
                discarded: true,
            });
        }

        // An assumed (v1) base is never a no-op rebase, even when the
        // recorded head matches: `--from` must prove the base (or the
        // missing-`--from` error below must fire).
        if index.head == ref_state.head
            && index.index_generation == ref_state.generation
            && !index.base_assumed
        {
            return Ok(IndexRebaseReport {
                base: index.head,
                head: ref_state.head,
                entries: index.entries().len(),
                staged: 0,
                conflicts: Vec::new(),
                resolution: None,
                discarded: false,
            });
        }

        let base_head = match options.from.as_deref() {
            Some(revision) => {
                let id = self.resolve_revision(revision)?;
                match self.store.read(id)? {
                    Object::Commit(_) => id,
                    other => {
                        return Err(CoreError::InvalidRevision(format!(
                            "{revision} is a {:?}, not a commit",
                            other.object_type()
                        )))
                    }
                }
            }
            None if index.base_assumed => {
                return Err(CoreError::RecoveryRequired(
                    "the index base cannot be proven (v1); pass `--from <commit>` or `--discard-staged`"
                        .to_owned(),
                ))
            }
            None => index.head,
        };

        let (base_entries, _base_mounts) = self.tree_entries_and_mounts_at(base_head)?;
        let (head_entries, head_mounts) = self.tree_entries_and_mounts_at(ref_state.head)?;
        // A mount is not part of the index: its contents live in the nested
        // sideline repository. Files that became a mount in HEAD are dropped
        // from the base side, and staged files under a new mount are rejected
        // instead of silently disappearing.
        if let Some(entry) = index
            .entries()
            .iter()
            .find(|entry| path_under_mount(&entry.path, &head_mounts))
        {
            return Err(CoreError::Config(format!(
                "staged path {} is under a mount in HEAD; commit or unstage it before rebasing",
                entry.path
            )));
        }
        let base_entries: Vec<IndexEntry> = base_entries
            .into_iter()
            .filter(|entry| !path_under_mount(&entry.path, &head_mounts))
            .collect();

        let base_map: BTreeMap<&str, RebaseKey> = base_entries
            .iter()
            .map(|entry| (entry.path.as_str(), rebase_key(entry)))
            .collect();
        let ours_map: BTreeMap<&str, &IndexEntry> = index
            .entries()
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();
        let theirs_map: BTreeMap<&str, &IndexEntry> = head_entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();

        let mut paths: BTreeSet<&str> = BTreeSet::new();
        paths.extend(base_map.keys().copied());
        paths.extend(ours_map.keys().copied());
        paths.extend(theirs_map.keys().copied());

        let mut merged: Vec<IndexEntry> = Vec::with_capacity(paths.len());
        let mut conflicts: Vec<String> = Vec::new();
        let mut staged = 0usize;
        for path in paths {
            let ours = ours_map.get(path).copied();
            let theirs = theirs_map.get(path).copied();
            let ours_key = ours.map(rebase_key);
            let theirs_key = theirs.map(rebase_key);
            let selected =
                match merge_value(base_map.get(path), ours_key.as_ref(), theirs_key.as_ref()) {
                    Some(Some(value)) => {
                        if ours_key == Some(value) {
                            ours
                        } else {
                            theirs
                        }
                    }
                    Some(None) => None,
                    None => {
                        conflicts.push(path.to_owned());
                        match options.strategy {
                            IndexRebaseStrategy::Abort => None,
                            IndexRebaseStrategy::Ours => ours,
                            IndexRebaseStrategy::Theirs => theirs,
                        }
                    }
                };
            if selected.map(rebase_key) != theirs_key {
                staged += 1;
            }
            if let Some(entry) = selected {
                merged.push(entry.clone());
            }
        }
        if !conflicts.is_empty() && options.strategy == IndexRebaseStrategy::Abort {
            return Err(CoreError::IndexRebaseConflict(conflicts));
        }
        // Validate the merged path set (duplicates, case collisions, prefix
        // conflicts) before touching the worktree so a bad merge cannot leave
        // files written under an index that was never updated.
        Index::new(
            self.line_id,
            ref_state.head,
            ref_state.generation,
            now_ns(),
            merged.clone(),
        )?;

        let view = self.active_view()?;
        let in_view =
            |path: &str| -> bool { view.as_ref().map(|view| view.matches(path)).unwrap_or(true) };
        let merged_paths: BTreeSet<String> =
            merged.iter().map(|entry| entry.path.clone()).collect();
        let mut final_entries: Vec<IndexEntry> = Vec::with_capacity(merged.len());
        let mut pending_writes: Vec<(IndexEntry, PathBuf)> = Vec::new();
        let mut deletes: Vec<PathBuf> = Vec::new();
        let mut touched: BTreeSet<PathBuf> = BTreeSet::new();

        // Classify every merged entry before mutating anything.
        for entry in merged {
            let ours = ours_map.get(entry.path.as_str()).copied();
            if ours.is_some_and(|ours| rebase_key(ours) == rebase_key(&entry)) {
                final_entries.push(ours.expect("checked above").clone());
                continue;
            }
            if !in_view(&entry.path) {
                final_entries.push(entry);
                continue;
            }
            let full = worktree::safe_worktree_path(&self.root, &entry.path)?;
            match fs::symlink_metadata(&full) {
                Err(error) if worktree::is_missing(&error) => {
                    if ours.is_some() {
                        // The file disappeared after its staged content was
                        // recorded; writing would resurrect a deleted file.
                        return Err(CoreError::DirtyWorktree(entry.path.clone()));
                    }
                    pending_writes.push((entry, full));
                }
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || worktree::is_reparse_point(&metadata) =>
                {
                    return Err(CoreError::SymlinkUnsupported(entry.path.clone()));
                }
                Ok(metadata) if metadata.is_file() => {
                    if self.worktree_matches_entry(&full, &metadata, &entry)? {
                        final_entries.push(self.entry_from_worktree(&entry, &metadata)?);
                    } else if let Some(ours) = ours {
                        if self.worktree_matches_entry(&full, &metadata, ours)? {
                            pending_writes.push((entry, full));
                        } else {
                            return Err(CoreError::DirtyWorktree(entry.path.clone()));
                        }
                    } else {
                        // A path new in HEAD already exists as an untracked file.
                        return Err(CoreError::UntrackedConflict(entry.path.clone()));
                    }
                }
                Ok(_) => return Err(CoreError::UntrackedConflict(entry.path.clone())),
                Err(error) => return Err(error.into()),
            }
        }

        // Paths removed by the merge may only be deleted when the file still
        // matches the index; otherwise the local edit is kept and this aborts.
        for (path, ours) in &ours_map {
            if merged_paths.contains(*path) || !in_view(path) {
                continue;
            }
            let full = worktree::safe_worktree_path(&self.root, path)?;
            match fs::symlink_metadata(&full) {
                Err(error) if worktree::is_missing(&error) => {}
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || worktree::is_reparse_point(&metadata) =>
                {
                    return Err(CoreError::SymlinkUnsupported((*path).to_owned()));
                }
                Ok(metadata) if metadata.is_file() => {
                    if !self.worktree_matches_entry(&full, &metadata, ours)? {
                        return Err(CoreError::DirtyWorktree((*path).to_owned()));
                    }
                    deletes.push(full);
                }
                Ok(_) => return Err(CoreError::UntrackedConflict((*path).to_owned())),
                Err(error) => return Err(error.into()),
            }
        }

        for full in deletes {
            metro_vrw::remove_file(&full)?;
            if let Some(parent) = full.parent() {
                touched.insert(parent.to_path_buf());
                prune_empty_dirs(&self.root, parent)?;
            }
        }
        for (entry, full) in pending_writes {
            let updated = self.write_checkout_entry(&entry, &full, &mut touched)?;
            final_entries.push(updated);
        }
        for dir in touched {
            if dir.is_dir() {
                metro_vrw::fsync_directory_with(&dir, self.durability())?;
            }
        }

        let next = Index::new(
            self.line_id,
            ref_state.head,
            ref_state.generation,
            now_ns(),
            final_entries,
        )?;
        self.write_index_file_tx(tx, &next, &self.index_path())?;
        let _ = crate::audit::record_with(
            &self.metro_dir,
            "index.rebase",
            ref_state.head,
            self.durability(),
        );
        let resolved = !conflicts.is_empty();
        Ok(IndexRebaseReport {
            base: base_head,
            head: ref_state.head,
            entries: next.entries().len(),
            staged,
            conflicts,
            resolution: resolved.then_some(options.strategy),
            discarded: false,
        })
    }

    /// Delete leftover temp files. Returns how many were removed.
    pub fn prune_temp_files(&self) -> Result<usize, CoreError> {
        let _lock = self.lock()?;
        let mut count = 0;
        for path in worktree::list_temp_files(&self.metro_dir)? {
            fs::remove_file(path)?;
            count += 1;
        }
        for path in worktree::list_worktree_temp_files(&self.root)? {
            fs::remove_file(path)?;
            count += 1;
        }
        Ok(count)
    }

    /// Remove corrupt **unreachable** loose objects (unsafe power-loss cleanup).
    ///
    /// Reachability is collected exactly like `gc`, including every line, index,
    /// `index.next`, tag, tombstone, pin and addon session. If the walk itself
    /// fails (for example a reachable object is corrupt), nothing is removed.
    /// Valid unreachable objects are kept; corrupt packed objects cannot be
    /// removed individually and are only reported.
    pub fn prune_corrupt_objects(&self, dry_run: bool) -> Result<CorruptPruneReport, CoreError> {
        let _repo = self.repo_lock()?;
        let _sessions = crate::addon_session::lock_for_gc(&self.metro_dir, self.lock_timeout)?;
        let _locks = self.lock_all_lines()?;

        let (lines, tags, tombstones, pins, sessions) = self.reachability_inputs()?;
        let inputs = crate::reachability::RootInputs {
            lines: &lines,
            tags: &tags,
            tombstones: &tombstones,
            pins: &pins,
            sessions: &sessions,
        };
        let analysis = crate::reachability::analyze(
            &self.store,
            &self.metro_dir,
            &inputs,
            self.config.max_path_bytes,
        );
        if !analysis.ok() {
            let first = analysis
                .errors
                .first()
                .map(|issue| issue.message.clone())
                .unwrap_or_default();
            return Err(CoreError::Config(format!(
                "refused: reachability is incomplete: {first}"
            )));
        }
        let reachable = analysis.reachable;

        let loose = self.store.list_loose_object_ids()?;
        let packed = self.store.packed_ids()?;
        let mut report = CorruptPruneReport {
            dry_run,
            scanned_loose: loose.len(),
            ..CorruptPruneReport::default()
        };
        let mut touched: BTreeSet<PathBuf> = BTreeSet::new();
        for id in loose {
            if reachable.contains(&id) {
                continue;
            }
            report.unreachable_loose += 1;
            match self.store.read(id) {
                Ok(_) => report.kept_valid += 1,
                Err(StorageError::ObjectNotFound(_)) => {}
                Err(StorageError::CorruptObject(_)) | Err(StorageError::Format(_)) => {
                    report.corrupt_unreachable += 1;
                    if !dry_run {
                        let path = self.store.object_path(id);
                        metro_vrw::remove_file(&path)?;
                        if let Some(parent) = path.parent() {
                            touched.insert(parent.to_path_buf());
                        }
                        report.removed += 1;
                    }
                }
                Err(_) => report.skipped_unreadable += 1,
            }
        }
        for id in packed {
            if reachable.contains(&id) {
                continue;
            }
            if let Err(error) = self.store.read(id) {
                if matches!(
                    error,
                    StorageError::CorruptObject(_)
                        | StorageError::Format(_)
                        | StorageError::PackCorrupt(_)
                ) {
                    report.packed_corrupt += 1;
                }
            }
        }
        if !dry_run {
            for dir in touched {
                if dir.is_dir() {
                    metro_vrw::fsync_directory_with(&dir, Durability::Critical)?;
                }
            }
        }
        if report.removed > 0 {
            let _ = crate::audit::record_with(
                &self.metro_dir,
                "fsck.prune-corrupt",
                ObjectId::ZERO,
                self.durability(),
            );
        }
        Ok(report)
    }

    fn ensure_line_open(&self) -> Result<(), CoreError> {
        if let Some(meta) = self.lines.read(self.line_id)? {
            if !meta.is_open() {
                return Err(CoreError::LineClosed(meta.name));
            }
        }
        Ok(())
    }

    fn lock(&self) -> Result<metro_vrw::HeldLocks, CoreError> {
        Ok(self.vrw.lock(Scope::Line(self.line_id))?)
    }

    fn repo_lock(&self) -> Result<metro_vrw::HeldLocks, CoreError> {
        Ok(self.vrw.lock(Scope::Repo)?)
    }

    fn recover_locked(&self, tx: &metro_vrw::Tx<'_>) -> Result<(), CoreError> {
        let ref_state = self.ref_state()?;
        if !ref_state.head.is_zero() {
            match self.store.read(ref_state.head) {
                Ok(Object::Commit(_)) => {}
                Ok(other) => {
                    return Err(CoreError::CorruptRef(format!(
                        "head is not a commit: {:?}",
                        other.object_type()
                    )))
                }
                Err(error) => {
                    return Err(CoreError::CorruptRef(format!(
                        "head object is unreadable: {error}; run `metro recover --list` and `metro recover --to <commit>`"
                    )))
                }
            }
        }
        let index = if self.index_path().is_file() {
            match self.read_index() {
                Ok(index) => Some(index),
                Err(CoreError::CorruptIndex(_)) => {
                    // A corrupt index is recoverable: rebuild it from HEAD.
                    remove_if_exists(&self.index_path())?;
                    let _ = crate::audit::record_with(
                        &self.metro_dir,
                        "recover.rebuild-index",
                        ref_state.head,
                        self.durability(),
                    );
                    None
                }
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let next = if self.index_next_path().is_file() {
            match Index::read(&self.index_next_path(), self.line_id) {
                Ok(index) => {
                    self.check_index_limits(&index)?;
                    Some(index)
                }
                Err(CoreError::CorruptIndex(_)) => {
                    remove_if_exists(&self.index_next_path())?;
                    let _ = crate::audit::record_with(
                        &self.metro_dir,
                        "recover.discard-index-next",
                        ref_state.head,
                        self.durability(),
                    );
                    None
                }
                Err(error) => return Err(error),
            }
        } else {
            None
        };

        let decision = recovery::decide(
            RefState {
                head: ref_state.head,
                generation: ref_state.generation,
            },
            index.as_ref().map(|index| IndexState {
                head: index.head,
                generation: index.index_generation,
            }),
            next.as_ref().map(|index| IndexState {
                head: index.head,
                generation: index.index_generation,
            }),
        );

        // A `base_assumed` (v1) index cannot prove the base its entries were
        // staged against. Recovery must not silently accept it as matching
        // the ref: refuse like a base mismatch, which `index rebase`
        // tolerates on its way to proving the base with `--from`, while
        // `index migrate` (which never calls recovery) rebuilds it.
        let index_assumed = index.as_ref().is_some_and(|index| index.base_assumed);
        let next_assumed = next.as_ref().is_some_and(|index| index.base_assumed);
        match decision {
            IndexRecovery::Nothing => {
                if index_assumed {
                    Err(base_assumed_rebase_required())
                } else {
                    Ok(())
                }
            }
            IndexRecovery::ApplyNext => {
                self.rename_index_file_tx(tx, &self.index_next_path(), &self.index_path())?;
                if next_assumed {
                    Err(base_assumed_rebase_required())
                } else {
                    Ok(())
                }
            }
            IndexRecovery::DiscardNext => {
                remove_if_exists(&self.index_next_path())?;
                if index_assumed {
                    Err(base_assumed_rebase_required())
                } else {
                    Ok(())
                }
            }
            IndexRecovery::RebuildIndex => {
                let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
                self.write_index_file_tx(tx, &rebuilt, &self.index_path())?;
                Ok(())
            }
            IndexRecovery::DiscardNextAndRebuildIndex => {
                remove_if_exists(&self.index_next_path())?;
                let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
                self.write_index_file_tx(tx, &rebuilt, &self.index_path())?;
                Ok(())
            }
            IndexRecovery::RebaseRequired | IndexRecovery::DiscardNextAndRebase => {
                if matches!(decision, IndexRecovery::DiscardNextAndRebase) {
                    remove_if_exists(&self.index_next_path())?;
                }
                let _ = crate::audit::record_with(
                    &self.metro_dir,
                    "recover.rebase-required",
                    ref_state.head,
                    self.durability(),
                );
                if index_assumed {
                    return Err(base_assumed_rebase_required());
                }
                let index_head = index.as_ref().map(|index| index.head);
                Err(CoreError::RebaseRequired(rebase_message(
                    index_head,
                    ref_state.head,
                )))
            }
        }
    }

    fn rebuild_index(&self, head: ObjectId, generation: u64) -> Result<Index, CoreError> {
        if head.is_zero() {
            let mut index = Index::empty(self.line_id);
            index.index_generation = generation;
            index.written_at_ns = now_ns();
            return Ok(index);
        }
        let commit = self.read_commit(head)?;
        let entries = self.tree_entries_typed(commit.tree_id())?;
        Index::new(self.line_id, head, generation, now_ns(), entries)
    }

    /// Verify the commit object and its tree graph (not the whole history).
    ///
    /// Parents are verified by `read_commit` in the commit path; deep history
    /// verification is `fsck`'s job.
    fn verify_new_commit(
        &self,
        commit_id: metro_domain::CommitId,
        tree_id: metro_domain::TreeId,
    ) -> Result<(), CoreError> {
        let commit_id = commit_id.as_object();
        let tree_id = tree_id.as_object();
        // The commit object is small; read it fully. The 100k blobs referenced
        // by the tree are checked for existence and kind only (header read),
        // not hash/decompress: `add` validated content at write time and
        // `fsck` performs the full hash pass. This keeps "a ref never points
        // at a missing/mistyped object" without re-reading every blob.
        match self.store.read(commit_id)? {
            Object::Commit(_) => {}
            other => {
                return Err(CoreError::CorruptIndex(format!(
                    "new object is {:?}, expected commit: {commit_id}",
                    other.object_type()
                )))
            }
        }
        let mut stack = vec![tree_id];
        let mut visited = HashSet::new();
        let mut checks: Vec<(ObjectId, ObjectType)> = Vec::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            match self.store.object_type(id)? {
                ObjectType::Tree => match self.store.read(id)? {
                    Object::Tree(tree) => {
                        for entry in tree.entries() {
                            match entry.kind {
                                TreeEntryKind::Mount => {
                                    // The sideline head lives in its own store.
                                }
                                TreeEntryKind::Tree => stack.push(entry.id),
                                TreeEntryKind::Blob => checks.push((entry.id, ObjectType::Blob)),
                                TreeEntryKind::ChunkList => match self.store.read(entry.id)? {
                                    Object::ChunkList(list) => {
                                        for chunk in list.chunks() {
                                            checks.push((chunk.id, ObjectType::Blob));
                                        }
                                    }
                                    other => {
                                        return Err(CoreError::CorruptIndex(format!(
                                            "{} is {:?}, expected chunk list",
                                            entry.id,
                                            other.object_type()
                                        )))
                                    }
                                },
                            }
                        }
                    }
                    other => {
                        return Err(CoreError::CorruptIndex(format!(
                            "{id} is {:?}, expected tree",
                            other.object_type()
                        )))
                    }
                },
                ObjectType::Blob | ObjectType::ChunkList => {
                    return Err(CoreError::CorruptIndex(format!(
                        "tree entry {id} is not a tree"
                    )))
                }
                ObjectType::Commit => {
                    return Err(CoreError::CorruptIndex(format!(
                        "tree points at a commit: {id}"
                    )))
                }
            }
        }
        self.verify_checked_objects(checks)
    }

    /// Check existence and object kind for the referenced blobs in parallel.
    /// Headers only; content hashes are `fsck`'s responsibility (D15).
    fn verify_checked_objects(&self, checks: Vec<(ObjectId, ObjectType)>) -> Result<(), CoreError> {
        if checks.is_empty() {
            return Ok(());
        }
        const WORKERS: usize = 8;
        let workers = WORKERS.min(checks.len());
        let chunk_size = checks.len().div_ceil(workers).max(1);
        let store = &self.store;
        let verify_start = profile::stamp();
        let mut error: Option<CoreError> = None;
        std::thread::scope(|scope| {
            let mut handles = Vec::new();
            for slice in checks.chunks(chunk_size) {
                handles.push(scope.spawn(move || -> Result<(), CoreError> {
                    for (id, expected) in slice {
                        let actual = store.object_type(*id)?;
                        if actual != *expected {
                            return Err(CoreError::CorruptIndex(format!(
                                "{id} is {actual:?}, expected {expected:?}"
                            )));
                        }
                    }
                    Ok(())
                }));
            }
            for handle in handles {
                match handle.join() {
                    Ok(Ok(())) => {}
                    Ok(Err(found)) => {
                        if error.is_none() {
                            error = Some(found);
                        }
                    }
                    Err(_) => {
                        if error.is_none() {
                            error = Some(CoreError::CorruptIndex(
                                "object verification thread panicked".to_owned(),
                            ));
                        }
                    }
                }
            }
        });
        profile::since(profile::VERIFY_OBJECTS, verify_start);
        match error {
            Some(found) => Err(found),
            None => Ok(()),
        }
    }

    fn read_commit(&self, id: ObjectId) -> Result<Commit, CoreError> {
        match self.store.read(id)? {
            Object::Commit(commit) => Ok(commit),
            other => Err(CoreError::CorruptRef(format!(
                "expected commit, got {:?}: {id}",
                other.object_type()
            ))),
        }
    }

    /// Typed commit read (M-14).
    pub fn read_commit_id(&self, id: CommitId) -> Result<Commit, CoreError> {
        self.read_commit(id.as_object())
    }

    fn line_dir(&self) -> PathBuf {
        self.metro_dir.join("lines").join(self.line_id.to_hex())
    }
}

/// True for a composite fork sideline id (`[BranchlineID]-[SidelineID]`).
pub(crate) fn is_fork_sideline_id(id: &str) -> bool {
    match id.split_once('-') {
        Some((branchline, sideline)) => is_hex_id(branchline) && is_hex_id(sideline),
        None => false,
    }
}

/// The original sideline id encoded in a fork sideline id's suffix.
fn fork_base_sideline_id(id: &str) -> Option<&str> {
    if !is_fork_sideline_id(id) {
        return None;
    }
    id.split_once('-').map(|(_, sideline)| sideline)
}

/// True for a 32-character lowercase hex id (line / sideline ids).
fn is_hex_id(value: &str) -> bool {
    value.len() == 32
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn short_hex(id: ObjectId) -> String {
    id.to_hex()[..8].to_owned()
}

/// Validate the id recorded in an imported sideline pack before using it as a
/// directory name.
fn validate_sideline_pack_id(id: &str) -> Result<(), CoreError> {
    if is_hex_id(id) {
        return Ok(());
    }
    if is_fork_sideline_id(id) {
        return Ok(());
    }
    Err(CoreError::Config(format!(
        "pack.toml: invalid sideline id {id:?}"
    )))
}

/// Local HEAD of the sideline at `relative` inside a branchline checkout.
fn fork_sideline_head(checkout: &Path, relative: &str) -> Result<Option<ObjectId>, CoreError> {
    let root = worktree::safe_worktree_path(checkout, relative)?;
    if !root.join(sideline::SIDELINE_DIR).is_dir() {
        return Ok(None);
    }
    let nested = Repository::open_named(&root, sideline::SIDELINE_DIR)?;
    Ok(Some(nested.head()?))
}

/// Head recorded in a pack's `pack.toml`, if the file exists.
fn read_pack_head(path: &Path) -> Result<Option<ObjectId>, CoreError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    };
    let meta: PackMeta =
        toml::from_str(&text).map_err(|error| CoreError::Config(format!("pack.toml: {error}")))?;
    let head = ObjectId::from_hex(&meta.head)
        .map_err(|_| CoreError::Config("pack.toml: invalid head".to_owned()))?;
    Ok(Some(head))
}

/// Repository-relative paths that contain a `.metro_sideline` sidecar.
///
/// Nested sidelines are not supported, so the walk stops at a sidecar. Hidden
/// entries (`.metro*`, `.git`) are skipped, matching the worktree scanner.
fn sideline_sidecar_paths(root: &Path) -> Result<Vec<String>, CoreError> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), String::new())];
    while let Some((dir, relative)) = stack.pop() {
        if !relative.is_empty() && dir.join(sideline::SIDELINE_DIR).is_dir() {
            out.push(relative);
            continue;
        }
        let read = match fs::read_dir(&dir) {
            Ok(read) => read,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        for entry in read {
            let entry = entry?;
            let name = entry.file_name().to_string_lossy().into_owned();
            if worktree::is_ignored_name(&name) || !entry.file_type()?.is_dir() {
                continue;
            }
            let child = if relative.is_empty() {
                name
            } else {
                format!("{relative}/{name}")
            };
            stack.push((entry.path(), child));
        }
    }
    out.sort();
    Ok(out)
}

/// One parent-navigation step parsed from a revision suffix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum RevisionStep {
    /// `~N`: follow the first parent N times (`~` alone means once).
    FirstParent(usize),
    /// `^N`: select the Nth parent (1-based; `^` alone means `^1`).
    Parent(usize),
}

/// Split `rev~2^1` into the base revision and its suffix steps.
///
/// Returns `None` for a malformed expression (empty base, non-numeric or
/// overflowing count, `^0`, or trailing junk after a suffix).
fn parse_revision_steps(value: &str) -> Option<(&str, Vec<RevisionStep>)> {
    let Some(start) = value.find(|c: char| c == '~' || c == '^') else {
        return if value.is_empty() {
            None
        } else {
            Some((value, Vec::new()))
        };
    };
    let base = &value[..start];
    if base.is_empty() {
        return None;
    }
    let bytes = value.as_bytes();
    let mut steps = Vec::new();
    let mut position = start;
    while position < bytes.len() {
        let marker = bytes[position];
        if marker != b'~' && marker != b'^' {
            return None;
        }
        position += 1;
        let digits_start = position;
        while position < bytes.len() && bytes[position].is_ascii_digit() {
            position += 1;
        }
        let count = if digits_start == position {
            1
        } else {
            value[digits_start..position].parse::<usize>().ok()?
        };
        if marker == b'~' {
            steps.push(RevisionStep::FirstParent(count));
        } else {
            if count == 0 {
                return None;
            }
            steps.push(RevisionStep::Parent(count));
        }
    }
    Some((base, steps))
}

fn worktree_file_matches_entry(
    entry: &IndexEntry,
    file: &worktree::WorktreeFile,
    index_written_at_ns: i64,
) -> bool {
    file.is_file
        && file.size == entry.size
        && file.mtime_ns == entry.mtime_ns
        && file.ctime_ns == entry.ctime_ns
        && entry.mtime_ns < index_written_at_ns
}

/// Index entries that differ from `head_entries` (staged additions and
/// modifications), plus head paths missing from the index (staged deletions).
///
/// Both inputs are sorted by path; this is the same merge `status` uses for its
/// staged list, kept here so `recover --to` can carry staged work across a
/// ref move without touching the worktree.
fn staged_overlay(index: &Index, head_entries: &[IndexEntry]) -> (Vec<IndexEntry>, Vec<String>) {
    let mut staged = Vec::new();
    let mut deleted = Vec::new();
    let mut head_iter = head_entries.iter().peekable();
    for entry in index.entries() {
        while let Some(head) = head_iter.peek() {
            if head.path.as_str() >= entry.path.as_str() {
                break;
            }
            deleted.push(head_iter.next().expect("peeked").path.clone());
        }
        match head_iter.peek() {
            Some(head) if head.path == entry.path => {
                let head = head_iter.next().expect("peeked");
                if head.blob_id != entry.blob_id || head.mode != entry.mode {
                    staged.push(entry.clone());
                }
            }
            _ => staged.push(entry.clone()),
        }
    }
    for head in head_iter {
        deleted.push(head.path.clone());
    }
    (staged, deleted)
}

fn metadata_matches_entry(
    entry: &IndexEntry,
    metadata: &fs::Metadata,
    index_written_at_ns: i64,
) -> bool {
    metadata.is_file()
        && metadata.len() == entry.size
        && metadata.modified().map(system_time_ns).unwrap_or(-1) == entry.mtime_ns
        && metadata.created().map(system_time_ns).unwrap_or(-1) == entry.ctime_ns
        && entry.mtime_ns < index_written_at_ns
}

fn path_under_mount(path: &str, mounts: &[MountEntry]) -> bool {
    mounts
        .iter()
        .any(|mount| path == mount.path || path.starts_with(&format!("{}/", mount.path)))
}

fn copy_dir_all(source: &Path, destination: &Path) -> Result<(), CoreError> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            copy_dir_all(&entry.path(), &target)?;
        } else {
            fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

/// Path for a tracked index entry during `status`.
///
/// The status walk already visited every real directory, so a path whose parent
/// is in `walked_dirs` was reached through real directories. Joining directly
/// avoids `safe_worktree_path`, which costs one `symlink_metadata` per path
/// component (2 extra stats per file for `d0/f1.txt`).
///
/// Anything else (missing parent, symlinked parent, reparse point) falls back to
/// the full check, so a hostile worktree is still rejected.
///
/// A tracked file that was *replaced by a symlink* is now reported as modified
/// (the caller's `symlink_metadata` sees a non-file) instead of failing the
/// whole command; `add` / `checkout` still reject symlinks.
fn remove_if_exists(path: &Path) -> Result<(), CoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if worktree::is_missing(&error) => Ok(()),
        Err(error) => Err(error.into()),
    }
}

/// First 12 hex characters of an object id, for error messages.
fn short_id(id: ObjectId) -> String {
    let hex = id.to_hex();
    hex[..hex.len().min(12)].to_owned()
}

/// Guidance for an index whose base cannot be proven (a v1 `base_assumed`
/// index): the caller must prove the base with `index rebase --from`, or
/// discard it with `index migrate`, before committing.
fn base_assumed_message() -> String {
    "the index base cannot be proven (v1 index); run `metro index rebase --from <rev>` \
     to prove the base, or `metro index migrate` to rebuild the index"
        .to_owned()
}

fn base_assumed_rebase_required() -> CoreError {
    CoreError::RebaseRequired(base_assumed_message())
}

fn rebase_message(index_head: Option<ObjectId>, ref_head: ObjectId) -> String {
    match index_head {
        Some(head) => format!(
            "index is based on {} but the ref is {}",
            short_id(head),
            short_id(ref_head)
        ),
        None => format!("index is missing; ref is {}", short_id(ref_head)),
    }
}

enum RemoveOutcome {
    Removed,
    Missing,
    Busy,
}

/// Delete one fanout directory's loose copies. Returns the number removed and
/// the ids that were busy (kept for a later run).
fn remove_loose_group(files: &[(ObjectId, PathBuf)]) -> Result<(usize, Vec<ObjectId>), CoreError> {
    let mut removed = 0;
    let mut busy = Vec::new();
    for (id, path) in files {
        match remove_file_with_retry(path)? {
            RemoveOutcome::Removed => removed += 1,
            RemoveOutcome::Missing => {}
            RemoveOutcome::Busy => busy.push(*id),
        }
    }
    Ok((removed, busy))
}

/// Remove a loose object, retrying briefly. Windows reports a sharing
/// violation while a reader still has the file open; pruning keeps such an
/// object instead of failing the whole run (it is retried next time).
fn remove_file_with_retry(path: &Path) -> Result<RemoveOutcome, CoreError> {
    for attempt in 0..5 {
        match fs::remove_file(path) {
            Ok(()) => return Ok(RemoveOutcome::Removed),
            Err(error) if worktree::is_missing(&error) => return Ok(RemoveOutcome::Missing),
            Err(error) => {
                if attempt < 4 {
                    std::thread::sleep(Duration::from_millis(20));
                } else {
                    let _ = error;
                    return Ok(RemoveOutcome::Busy);
                }
            }
        }
    }
    Ok(RemoveOutcome::Busy)
}

fn prune_empty_dirs(root: &Path, start: &Path) -> Result<(), CoreError> {
    let mut current = start;
    while current != root && current.starts_with(root) {
        let mut entries = fs::read_dir(current)?;
        if entries.next().is_some() {
            break;
        }
        drop(entries);
        fs::remove_dir(current)?;
        current = match current.parent() {
            Some(parent) => parent,
            None => break,
        };
    }
    Ok(())
}

fn generate_line_id() -> LineId {
    let seed = format!(
        "metro-line:{}:{}:{}",
        now_ns(),
        std::process::id(),
        LINE_ID_COUNTER.fetch_add(1, Ordering::Relaxed)
    );
    let id = object_id(seed.as_bytes());
    let mut bytes = [0u8; 16];
    bytes.copy_from_slice(&id.as_bytes()[..16]);
    LineId::from_bytes(bytes)
}

fn now_ns() -> i64 {
    system_time_ns(SystemTime::now())
}

fn system_time_ns(time: SystemTime) -> i64 {
    time.duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as i64)
        .unwrap_or(0)
}

#[cfg(unix)]
fn file_mode(metadata: &fs::Metadata) -> FileMode {
    use std::os::unix::fs::PermissionsExt;
    if metadata.permissions().mode() & 0o111 != 0 {
        FileMode::Executable
    } else {
        FileMode::Regular
    }
}

#[cfg(not(unix))]
fn file_mode(_metadata: &fs::Metadata) -> FileMode {
    FileMode::Regular
}

#[cfg(unix)]
fn apply_mode(path: &Path, mode: FileMode) -> Result<(), CoreError> {
    use std::os::unix::fs::PermissionsExt;
    let metadata = fs::metadata(path)?;
    let mut permissions = metadata.permissions();
    let current = permissions.mode();
    let next = match mode {
        FileMode::Executable => current | 0o111,
        FileMode::Regular => current & !0o111,
        _ => current,
    };
    if next != current {
        permissions.set_mode(next);
        fs::set_permissions(path, permissions)?;
    }
    Ok(())
}

#[cfg(not(unix))]
fn apply_mode(_path: &Path, _mode: FileMode) -> Result<(), CoreError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tree::write_tree_from_index;
    use metro_domain::TreeEntryKind;
    use metro_storage::StorageError;
    use metro_test_support::StoreWriteExt;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    /// Test writer: `metro-storage` is read-only (V5).
    struct TestWriter<'a>(&'a ObjectStore);

    impl ObjectWriter for TestWriter<'_> {
        fn write_object_deferred(&self, object: &Object) -> Result<ObjectId, CoreError> {
            Ok(metro_vrw::object::write_object(self.0, object)?)
        }

        fn write_object(&self, object: &Object) -> Result<ObjectId, CoreError> {
            Ok(metro_vrw::object::write_object(self.0, object)?)
        }

        fn flush_pending(&self) -> Result<(), CoreError> {
            Ok(())
        }
    }

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-repo-test-{}-{}",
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

    fn commit_files(repo: &Repository, message: &str) -> ObjectId {
        repo.add_paths(&[".".to_owned()]).unwrap();
        repo.commit(message).unwrap()
    }

    /// Simulate another process pushing a commit: build a tree from `parent`
    /// plus `files`, then advance the ref without touching the local index.
    fn external_commit(
        repo: &Repository,
        parent: ObjectId,
        files: &[(&str, &str)],
        message: &str,
    ) -> ObjectId {
        let mut entries = repo.tree_entries_at_commit(parent).unwrap();
        for (path, contents) in files {
            let blob = repo
                .store()
                .write(&Object::Blob(Blob::new(contents.as_bytes().to_vec())))
                .unwrap();
            match entries.iter_mut().find(|entry| entry.path == *path) {
                Some(entry) => {
                    entry.blob_id = blob;
                    entry.size = contents.len() as u64;
                    entry.flags = 0;
                }
                None => entries.push(
                    IndexEntry::new(
                        *path,
                        FileMode::Regular,
                        blob,
                        contents.len() as u64,
                        0,
                        0,
                        [0; 24],
                        0,
                    )
                    .unwrap(),
                ),
            }
        }
        let tree = write_tree_from_index(&TestWriter(repo.store()), &entries).unwrap();
        let identity = Identity::new("Other", "other@example.com", 0, 0);
        let commit = Commit::new(
            vec![parent],
            tree,
            identity.clone(),
            identity,
            message,
            repo.line_id(),
        )
        .unwrap();
        let id = repo.store().write(&Object::Commit(commit)).unwrap();
        let current = repo.ref_state().unwrap();
        repo.refs().update(current.generation, id.into()).unwrap();
        id
    }

    #[test]
    fn init_and_open() {
        let dir = TestDir::new();
        let repo = init(&dir);
        assert!(dir.0.join(".metro/config.toml").is_file());
        assert!(repo.index_path().is_file());
        assert_eq!(repo.ref_state().unwrap(), Ref::UNBORN);
        let reopened = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(reopened.line_id(), repo.line_id());
    }

    #[test]
    fn init_writes_central_line_metadata_and_current() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let meta = repo.line_meta("central").unwrap();
        assert_eq!(meta.name, "central");
        assert!(dir.0.join(".metro/current").is_file());
        assert_eq!(repo.line_id(), repo.central_line_id());
    }

    #[test]
    fn add_line_forks_the_current_head_and_selects_independently() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");

        let meta = repo.add_line("feature", None).unwrap();
        assert_eq!(meta.name, "feature");
        assert_eq!(meta.parent, format!("{first}"));

        let feature_id = LineId::from_hex(&meta.id).unwrap();
        let feature = repo.select_line(feature_id).unwrap();
        assert_eq!(feature.head().unwrap(), first);

        write(&dir, "b.txt", "two\n");
        let second = commit_files(&feature, "second");
        assert_eq!(feature.head().unwrap(), second);

        // The central line is unaffected and is still the current line.
        let reopened = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(reopened.head().unwrap(), first);
        assert_eq!(reopened.line_id(), reopened.central_line_id());
    }

    #[test]
    fn rename_line_updates_name_only() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let meta = repo.add_line("feature", None).unwrap();
        let renamed = repo.rename_line("feature", "feature-2").unwrap();
        assert_eq!(renamed.name, "feature-2");
        assert_eq!(renamed.id, meta.id);
        assert!(repo.resolve_line("feature-2").is_ok());
        assert!(matches!(
            repo.resolve_line("feature"),
            Err(CoreError::LineNotFound(_))
        ));
    }

    #[test]
    fn change_line_switches_worktree_and_current() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let meta = repo.add_line("feature", None).unwrap();
        let feature_id = LineId::from_hex(&meta.id).unwrap();

        repo.change_line("feature", false).unwrap();
        let feature = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(feature.line_id(), feature_id);
        write(&dir, "b.txt", "two\n");
        commit_files(&feature, "second");
        assert!(dir.0.join("b.txt").is_file());

        feature.change_line("central", false).unwrap();
        assert!(!dir.0.join("b.txt").exists());
        assert!(dir.0.join("a.txt").is_file());

        let central = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(central.line_id(), central.central_line_id());
        central.change_line("feature", false).unwrap();
        assert!(dir.0.join("b.txt").is_file());
    }

    #[test]
    fn prune_temp_files_removes_checkout_temps_but_not_user_tmp() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let temp = format!("{}1-1.tmp", metro_vrw::WORKTREE_TEMP_PREFIX);
        fs::write(dir.0.join(&temp), b"partial").unwrap();
        fs::write(dir.0.join("user.tmp"), b"keep").unwrap();

        // The reserved prefix is invisible to status, so an interrupted
        // checkout never shows up as an untracked file.
        let untracked = repo.status().unwrap().untracked;
        assert!(
            !untracked
                .iter()
                .any(|entry| entry.starts_with(".metro-tmp-")),
            "temp file leaked into status: {untracked:?}"
        );
        assert!(untracked.contains(&"user.tmp".to_owned()));

        assert_eq!(repo.prune_temp_files().unwrap(), 1);
        assert!(!dir.0.join(&temp).exists());
        assert!(dir.0.join("user.tmp").exists(), "user file was removed");
    }

    #[test]
    fn add_line_writes_an_index_for_the_new_line() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let meta = repo.add_line("feature", None).unwrap();

        // The forked index must name the new line, not the line it was created
        // from; otherwise `fsck --all-lines` reports a mismatch.
        let report = repo.fsck_all_lines().unwrap();
        assert!(report.ok(), "fsck errors: {:?}", report.errors);
        let feature = repo
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        assert_eq!(feature.read_index().unwrap().line_id.to_hex(), meta.id);
    }

    #[test]
    fn closed_line_rejects_commits() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let meta = repo.add_line("feature", None).unwrap();
        let feature_id = LineId::from_hex(&meta.id).unwrap();
        repo.close_line("feature", false).unwrap();

        let feature = repo.select_line(feature_id).unwrap();
        write(&dir, "a.txt", "one\n");
        assert!(matches!(
            feature.add_paths(&["a.txt".to_owned()]),
            Err(CoreError::LineClosed(_))
        ));
    }

    #[test]
    fn end_line_keeps_a_tombstone_and_removes_the_line() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        let meta = repo.add_line("feature", None).unwrap();
        let feature_id = LineId::from_hex(&meta.id).unwrap();
        repo.end_line("feature", "done", false).unwrap();

        assert!(matches!(
            repo.resolve_line("feature"),
            Err(CoreError::LineNotFound(_))
        ));
        let tombstones = repo.line_store().read_tombstones().unwrap();
        let tombstone = tombstones.lines.get(&feature_id.to_hex()).unwrap();
        assert_eq!(tombstone.head, format!("{first}"));
        assert_eq!(tombstone.reason, "done");
        assert_eq!(tombstone.name, "feature");
        let listed = repo.list_tombstones().unwrap();
        assert!(listed.iter().any(|(id, _)| id == &feature_id.to_hex()));
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn end_line_trashes_a_registered_branchline_checkout() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let entry = repo.add_branchline("feat", None).unwrap();
        let checkout = PathBuf::from(&entry.path);
        assert!(checkout.join(".metro_branchline").is_dir());

        let meta = repo.end_line("feat", "done", false).unwrap();
        assert_eq!(meta.name, "feat");
        assert!(!checkout.exists(), "checkout must leave .metro/branches");
        assert!(repo.list_branchlines().unwrap().is_empty());

        // The checkout is kept in trash without a marker pointing at the
        // deleted line.
        let trash = dir.0.join(".metro").join("trash");
        let trashed: Vec<PathBuf> = fs::read_dir(&trash)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(trashed.len(), 1);
        assert!(trashed[0].join("a.txt").is_file());
        assert!(!trashed[0].join(".metro_branchline").exists());
        assert!(matches!(
            repo.resolve_line("feat"),
            Err(CoreError::LineNotFound(_))
        ));
    }

    #[test]
    fn close_line_keeps_a_branchline_checkout_and_marks_it_closed() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let entry = repo.add_branchline("feat", None).unwrap();
        let checkout = PathBuf::from(&entry.path);

        let meta = repo.close_line("feat", false).unwrap();
        assert_eq!(meta.status, line::STATUS_CLOSED);
        assert!(checkout.join(".metro_branchline").is_dir());
        assert_eq!(repo.list_branchlines().unwrap().len(), 1);
    }

    #[test]
    fn end_line_refuses_unmerged_fork_sidelines_without_force() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        let entry = repo.add_branchline("feat", None).unwrap();
        let checkout = PathBuf::from(&entry.path);

        let fork = Repository::open_named(checkout.join("sub"), ".metro_sideline").unwrap();
        let fork_id = fork.sideline_id().unwrap();
        assert!(fork_id.starts_with(&entry.line_id));
        fs::write(checkout.join("sub").join("b.txt"), b"two\n").unwrap();
        fork.add_paths(&["b.txt".to_owned()]).unwrap();
        let fork_head = fork.commit("fork").unwrap();

        let error = repo.end_line("feat", "done", false).unwrap_err();
        let message = error.to_string();
        assert!(message.contains("unmerged"), "{message}");
        assert!(message.contains(&fork_id), "{message}");
        assert!(checkout.exists(), "a refusal must not touch the checkout");
        assert_eq!(repo.list_branchlines().unwrap().len(), 1);

        repo.end_line("feat", "done", true).unwrap();
        assert!(!checkout.exists());
        let pack = dir
            .0
            .join(".metro")
            .join("branchline")
            .join(&entry.line_id)
            .join("sideline")
            .join(&fork_id);
        assert!(pack.join("pack.toml").is_file());
        let meta: PackMeta =
            toml::from_str(&fs::read_to_string(pack.join("pack.toml")).unwrap()).unwrap();
        assert_eq!(meta.head, fork_head.to_string());
        assert!(pack.join("objects").is_dir());
    }

    #[test]
    fn tags_point_at_commits_and_are_immutable() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");

        let tagged = repo.create_tag("v0.1", None).unwrap();
        assert_eq!(tagged, first);
        assert!(matches!(
            repo.create_tag("v0.1", None),
            Err(CoreError::TagExists(_))
        ));
        assert_eq!(repo.list_tags().unwrap(), vec![("v0.1".to_owned(), first)]);

        repo.delete_tag("v0.1").unwrap();
        assert!(repo.list_tags().unwrap().is_empty());
        assert!(matches!(
            repo.delete_tag("v0.1"),
            Err(CoreError::TagNotFound(_))
        ));
    }

    #[test]
    fn fsck_all_lines_covers_lines_tags_and_tombstones() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        repo.create_tag("v0.1", None).unwrap();
        assert_eq!(repo.list_tags().unwrap()[0].1, first);

        let meta = repo.add_line("feature", None).unwrap();
        let feature_id = LineId::from_hex(&meta.id).unwrap();
        let feature = repo.select_line(feature_id).unwrap();
        write(&dir, "b.txt", "two\n");
        let second = commit_files(&feature, "second");

        let central = Repository::open(dir.0.as_path()).unwrap();
        central.end_line("feature", "done", false).unwrap();
        let report = central.fsck_all_lines().unwrap();
        assert!(report.ok(), "errors: {:?}", report.errors);
        assert!(report.unreachable.is_empty());

        // The ended line's commit is still reachable through its tombstone.
        let tombstones = central.line_store().read_tombstones().unwrap();
        assert_eq!(
            tombstones.lines[&feature_id.to_hex()].head,
            format!("{second}")
        );
    }

    #[test]
    fn recover_completes_a_pending_change() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let meta = repo.add_line("feature", None).unwrap();
        let feature_id = LineId::from_hex(&meta.id).unwrap();

        // Simulate a crash after checkout but before `current` was replaced.
        repo.line_store().write_current_next(feature_id).unwrap();
        repo.recover().unwrap();

        let reopened = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(reopened.line_id(), feature_id);
        assert!(!dir.0.join(".metro/current.next").exists());
    }

    #[test]
    fn commits_on_two_lines_run_concurrently() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let one = LineId::from_hex(&repo.add_line("one", None).unwrap().id).unwrap();
        let two = LineId::from_hex(&repo.add_line("two", None).unwrap().id).unwrap();

        let repo_one = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(one)
            .unwrap();
        let repo_two = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(two)
            .unwrap();
        let root_one = dir.0.clone();
        let root_two = dir.0.clone();

        let handle_one = std::thread::spawn(move || {
            fs::write(root_one.join("one.txt"), b"one\n").unwrap();
            repo_one.add_paths(&["one.txt".to_owned()]).unwrap();
            repo_one.commit("one").unwrap()
        });
        let handle_two = std::thread::spawn(move || {
            fs::write(root_two.join("two.txt"), b"two\n").unwrap();
            repo_two.add_paths(&["two.txt".to_owned()]).unwrap();
            repo_two.commit("two").unwrap()
        });

        let first = handle_one.join().unwrap();
        let second = handle_two.join().unwrap();
        assert_ne!(first, second);

        let reopened = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(reopened.line_head(one).unwrap(), first);
        assert_eq!(reopened.line_head(two).unwrap(), second);
    }

    #[test]
    fn branchline_has_its_own_checkout_and_shares_the_store() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");

        let entry = repo.add_branchline("feat", None).unwrap();
        let branch_dir = PathBuf::from(&entry.path);
        assert!(branch_dir.join("a.txt").is_file());
        assert!(branch_dir
            .join(".metro_branchline")
            .join("branchline.toml")
            .is_file());

        let branch = Repository::open_branchline(&branch_dir).unwrap();
        assert_eq!(branch.line_id().to_hex(), entry.line_id);
        assert_eq!(branch.head().unwrap(), repo.head().unwrap());

        fs::write(branch_dir.join("b.txt"), b"two\n").unwrap();
        branch.add_paths(&["b.txt".to_owned()]).unwrap();
        let second = branch.commit("second").unwrap();
        assert_eq!(branch.head().unwrap(), second);
        assert_ne!(repo.head().unwrap(), second);

        // The branchline line is visible from central and shares the store.
        let reopened = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(reopened.list_branchlines().unwrap().len(), 1);
        let line_id = LineId::from_hex(&entry.line_id).unwrap();
        assert_eq!(reopened.line_head(line_id).unwrap(), second);
    }

    #[test]
    fn migrate_bumps_format_and_keeps_history_readable() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        assert_eq!(repo.config().format_version, 1);

        assert_eq!(repo.migrate_format().unwrap(), 2);
        assert_eq!(repo.config().format_version, 2);

        let reopened = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(reopened.config().format_version, 2);
        assert!(reopened.fsck().unwrap().ok());
    }

    #[test]
    fn sideline_gets_an_independent_repository() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();

        let entry = repo.add_sideline("sub").unwrap();
        assert_eq!(entry.path, "sub");
        assert!(dir.0.join("sub/.metro_sideline/config.toml").is_file());
        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        assert!(!nested.head().unwrap().is_zero());

        // The parent's tree now holds a Mount and the worktree files are
        // ignored by status (they belong to the sideline).
        let status = repo.status().unwrap();
        assert!(status.mounts.iter().any(|mount| mount.path == "sub"));
        assert!(!status
            .untracked
            .iter()
            .any(|path| path.contains(".metro_sideline") || path.starts_with("sub/")));
        assert_eq!(repo.list_sidelines().unwrap().len(), 1);
    }

    #[test]
    fn commit_preserves_sideline_mounts() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        // The central backup is written by `sideline add` (v1.2 package F);
        // pack explicitly so this test also holds on its own.
        repo.pack_sideline("sub").unwrap();

        write(&dir, "b.txt", "two\n");
        repo.add_paths(&["b.txt".to_owned()]).unwrap();
        repo.commit("second").unwrap();

        let status = repo.status().unwrap();
        assert!(status.mounts.iter().any(|mount| mount.path == "sub"));
        assert!(!repo
            .read_index()
            .unwrap()
            .entries()
            .iter()
            .any(|entry| entry.path.starts_with("sub/")));
        assert!(repo.fsck().unwrap().ok());

        // Files under a mount cannot be staged into the parent line.
        fs::write(dir.0.join("sub/a.txt"), b"changed\n").unwrap();
        repo.add_paths(&["sub/a.txt".to_owned()]).unwrap();
        assert!(matches!(
            repo.commit("conflict"),
            Err(CoreError::InvalidPath(_))
        ));
    }

    #[test]
    fn checkout_materializes_sideline_mounts() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();

        fs::remove_file(dir.0.join("sub/a.txt")).unwrap();
        repo.checkout("HEAD").unwrap();
        assert!(dir.0.join("sub/a.txt").is_file());
    }

    #[test]
    fn merge_sideline_advances_the_mount() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();

        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        fs::write(dir.0.join("sub/b.txt"), b"two\n").unwrap();
        nested.add_paths(&["b.txt".to_owned()]).unwrap();
        let head = nested.commit("second").unwrap();

        let mount = repo.merge_sideline("sub").unwrap();
        assert_eq!(mount.head, head);
        let entry = repo
            .list_sidelines()
            .unwrap()
            .into_iter()
            .find(|entry| entry.path == "sub")
            .unwrap();
        assert!(entry.merged_into.is_none());
        let status = repo.status().unwrap();
        assert!(status
            .mounts
            .iter()
            .any(|existing| existing.path == "sub" && existing.head == head));
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn merge_sideline_records_merged_into_for_a_fork() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let base = repo.add_sideline("sub").unwrap();

        // Import a copy of the pack under a composite fork id.
        let fork_id = format!("{}-{}", "ab".repeat(16), base.id);
        let fork_pack = dir.0.join("fork-pack");
        copy_dir_all(
            &dir.0.join(".metro").join("sidelines").join(&base.id),
            &fork_pack,
        )
        .unwrap();
        let meta_path = fork_pack.join("pack.toml");
        let text = fs::read_to_string(&meta_path).unwrap();
        fs::write(
            &meta_path,
            text.replace(
                &format!("sideline_id = \"{}\"", base.id),
                &format!("sideline_id = \"{fork_id}\""),
            ),
        )
        .unwrap();

        let imported = repo.import_sideline("fork", &fork_pack).unwrap();
        assert_eq!(imported.id, fork_id);
        assert!(imported.merged_into.is_none());

        let mount = repo.merge_sideline("fork").unwrap();
        assert_eq!(mount.path, "fork");
        let fork = repo
            .list_sidelines()
            .unwrap()
            .into_iter()
            .find(|entry| entry.id == fork_id)
            .unwrap();
        assert_eq!(fork.merged_into.as_deref(), Some(base.id.as_str()));
    }

    #[test]
    fn index_rebase_allows_a_mount_head_change() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        let base = repo.head().unwrap();

        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        fs::write(dir.0.join("sub/b.txt"), b"two\n").unwrap();
        nested.add_paths(&["b.txt".to_owned()]).unwrap();
        let nested_head = nested.commit("second").unwrap();

        let (entries, mut mounts) = repo.tree_entries_and_mounts_at(base).unwrap();
        mounts[0].head = nested_head;
        let tree = write_tree_with_limits(
            &TestWriter(repo.store()),
            &entries,
            &mounts,
            repo.config().max_path_bytes,
        )
        .unwrap();
        let identity = Identity::new("Other", "other@example.com", 0, 0);
        let commit = Commit::new(
            vec![base],
            tree,
            identity.clone(),
            identity,
            "mount head",
            repo.line_id(),
        )
        .unwrap();
        let new_head = repo.store().write(&Object::Commit(commit)).unwrap();
        let current = repo.ref_state().unwrap();
        repo.refs()
            .update(current.generation, new_head.into())
            .unwrap();

        // The index still points at the old mount head; rebase must accept the
        // mount-only change and retarget the index to the new commit.
        let report = repo.rebase_index(IndexRebaseOptions::default()).unwrap();
        assert_eq!(report.head, new_head);
        assert_eq!(repo.read_index().unwrap().head, new_head);
        assert!(repo
            .status()
            .unwrap()
            .mounts
            .iter()
            .any(|mount| mount.path == "sub" && mount.head == nested_head));
    }

    #[test]
    fn sideline_add_splits_history_into_the_nested_repo() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        repo.migrate_format().unwrap();
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        write(&dir, "sub/a.txt", "two\n");
        commit_files(&repo, "second");
        write(&dir, "sub/b.txt", "three\n");
        commit_files(&repo, "third");

        let parent_head = repo.head().unwrap();
        let expected_subtree = repo
            .subtree_at(repo.read_commit(parent_head).unwrap().tree(), "sub")
            .unwrap()
            .expect("sub is committed at HEAD");

        let entry = repo.add_sideline("sub").unwrap();
        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        let log = nested.log(10).unwrap();
        let messages: Vec<&str> = log.iter().map(|entry| entry.commit.message()).collect();
        assert_eq!(messages, vec!["third", "second", "first"]);

        assert_eq!(
            nested.read_commit(nested.head().unwrap()).unwrap().tree(),
            expected_subtree,
            "nested HEAD must keep the parent subtree tree id"
        );

        // The parent mount points at the replayed head, and `add_sideline`
        // wrote the central pack.
        let mount = repo
            .status()
            .unwrap()
            .mounts
            .into_iter()
            .find(|mount| mount.path == "sub")
            .expect("sub is a mount");
        assert_eq!(mount.head, nested.head().unwrap());
        let pack = dir
            .0
            .join(".metro")
            .join("sidelines")
            .join(&entry.id)
            .join("objects");
        assert!(pack.is_dir());
        assert!(fs::read_dir(&pack).unwrap().next().is_some());
    }

    #[test]
    fn sideline_add_falls_back_when_the_path_has_no_committed_history() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        repo.migrate_format().unwrap();
        write(&dir, "root.txt", "root\n");
        commit_files(&repo, "root");
        write(&dir, "notes/n.txt", "draft\n");
        repo.add_paths(&["notes/n.txt".to_owned()]).unwrap();

        repo.add_sideline("notes").unwrap();
        let nested = Repository::open_named(dir.0.join("notes"), ".metro_sideline").unwrap();
        let log = nested.log(10).unwrap();
        assert_eq!(log.len(), 1);
        assert_eq!(log[0].commit.message(), "sideline init");
        let entries = nested.head_tree_entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "n.txt");
    }

    #[test]
    fn sideline_add_overlapping_an_existing_mount_is_rejected_without_side_effects() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "a/b/file.txt", "one\n");
        commit_files(&repo, "first");
        write(&dir, "a/other.txt", "other\n");
        commit_files(&repo, "second");
        repo.migrate_format().unwrap();
        repo.add_sideline("a/b").unwrap();
        let head_before = repo.head().unwrap();

        // A path containing the existing mount (`a` contains `a/b`) ...
        let error = repo.add_sideline("a").unwrap_err();
        assert!(matches!(error, CoreError::Config(_)), "{error:?}");
        assert!(error.to_string().contains("a/b"), "{error}");

        // ... and a path under the existing mount are both rejected by the
        // preflight, before any nested repository is created.
        write(&dir, "a/b/inner/x.txt", "x\n");
        let error = repo.add_sideline("a/b/inner").unwrap_err();
        assert!(matches!(error, CoreError::Config(_)), "{error:?}");
        assert!(error.to_string().contains("a/b"), "{error}");

        assert!(!dir.0.join("a/.metro_sideline").exists());
        assert!(!dir.0.join("a/b/inner/.metro_sideline").exists());
        let sidelines = repo.list_sidelines().unwrap();
        assert_eq!(sidelines.len(), 1);
        assert_eq!(sidelines[0].path, "a/b");
        assert_eq!(repo.head().unwrap(), head_before);
        assert_eq!(
            fs::read_to_string(dir.0.join("a/other.txt")).unwrap(),
            "other\n"
        );
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty(), "{:?}", status.staged);
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert!(status.untracked.is_empty(), "{:?}", status.untracked);
        assert!(status.mounts.iter().any(|mount| mount.path == "a/b"));
    }

    #[test]
    fn sideline_add_under_an_ancestor_sideline_dir_is_rejected_without_side_effects() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "root.txt", "root\n");
        write(&dir, "x/y/file.txt", "y\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        // An ancestor of `x/y` already looks like a sideline checkout, even
        // though no mount or registry entry exists for it.
        fs::create_dir_all(dir.0.join("x/.metro_sideline")).unwrap();
        let head_before = repo.head().unwrap();

        let error = repo.add_sideline("x/y").unwrap_err();
        assert!(matches!(error, CoreError::Config(_)), "{error:?}");
        assert!(error.to_string().contains("existing sideline"), "{error}");

        assert!(!dir.0.join("x/y/.metro_sideline").exists());
        assert!(repo.list_sidelines().unwrap().is_empty());
        assert_eq!(repo.head().unwrap(), head_before);
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty(), "{:?}", status.staged);
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert!(status.untracked.is_empty(), "{:?}", status.untracked);
    }

    #[test]
    fn sideline_add_rolls_back_when_the_mount_commit_fails_late() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "top.txt", "top\n");
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        write(&dir, "notes/n.txt", "draft\n");

        // Stage a file under the existing `sub` mount into the parent index.
        // The mount commit inside `add_sideline("notes")` rejects it -- but
        // only after the nested repo, the registry entry, the central pack
        // and the rewritten parent index already exist, so this exercises
        // the rollback path rather than the preflight.
        fs::write(dir.0.join("sub/a.txt"), b"changed\n").unwrap();
        repo.add_paths(&["sub/a.txt".to_owned()]).unwrap();
        let head_before = repo.head().unwrap();

        let error = repo.add_sideline("notes").unwrap_err();
        assert!(error.to_string().contains("sub/a.txt"), "{error}");
        assert!(!dir.0.join("notes/.metro_sideline").exists());
        assert_eq!(
            fs::read_to_string(dir.0.join("notes/n.txt")).unwrap(),
            "draft\n"
        );
        let sidelines = repo.list_sidelines().unwrap();
        assert_eq!(sidelines.len(), 1);
        assert_eq!(sidelines[0].path, "sub");
        assert_eq!(repo.head().unwrap(), head_before);
        // No phantom staged deletion (or staged mount file) may remain: the
        // parent index was rebuilt from HEAD.
        let index = repo.read_index().unwrap();
        let index_paths: Vec<&str> = index
            .entries()
            .iter()
            .map(|entry| entry.path.as_str())
            .collect();
        assert_eq!(index_paths, vec!["top.txt"]);
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty(), "{:?}", status.staged);
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert_eq!(status.untracked, vec!["notes/n.txt".to_owned()]);
    }

    #[test]
    fn pack_sideline_copies_objects_to_central() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let entry = repo.add_sideline("sub").unwrap();
        // `add` already wrote the pack; drop it so this test exercises the
        // copy path explicitly.
        fs::remove_dir_all(crate::sideline::pack_dir(repo.metro_dir(), &entry.id)).unwrap();

        let copied = repo.pack_sideline("sub").unwrap();
        assert!(copied > 0);
        let pack = dir
            .0
            .join(".metro")
            .join("sidelines")
            .join(&entry.id)
            .join("objects");
        assert!(pack.is_dir());
        assert!(fs::read_dir(&pack).unwrap().next().is_some());
    }

    #[test]
    fn restore_sideline_from_pack() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let entry = repo.add_sideline("sub").unwrap();
        repo.pack_sideline("sub").unwrap();

        let nested_before = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        let head = nested_before.head().unwrap();
        drop(nested_before);
        fs::remove_dir_all(dir.0.join("sub").join(".metro_sideline")).unwrap();

        repo.restore_sideline("sub").unwrap();
        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        assert_eq!(nested.sideline_id().unwrap(), entry.id);
        assert_eq!(nested.head().unwrap(), head);
        assert!(nested.fsck().unwrap().ok());
    }

    #[test]
    fn import_sideline_from_an_exported_pack_then_merge() {
        // Source repo: create and pack a sideline, then export the pack to a
        // directory outside the repository (as another machine would).
        let source = TestDir::new();
        let mut repo = init(&source);
        write(&source, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let entry = repo.add_sideline("sub").unwrap();
        repo.pack_sideline("sub").unwrap();
        let nested = Repository::open_named(source.0.join("sub"), ".metro_sideline").unwrap();
        let head = nested.head().unwrap();
        drop(nested);
        let source_pack = source.0.join(".metro").join("sidelines").join(&entry.id);
        let export = TestDir::new();
        let export_pack = export.0.join("pack");
        copy_dir_all(&source_pack, &export_pack).unwrap();

        // Target repo: import the pack, verify the parent tree is untouched,
        // then merge it as a mount.
        let target = TestDir::new();
        let target_repo = init(&target);
        write(&target, "keep.txt", "x\n");
        let parent_head = commit_files(&target_repo, "base");
        let imported = target_repo.import_sideline("sub", &export_pack).unwrap();
        assert_eq!(imported.id, entry.id);
        assert_eq!(imported.path, "sub");
        assert_eq!(
            target_repo.head().unwrap(),
            parent_head,
            "import must not commit a Mount"
        );
        let nested = Repository::open_named(target.0.join("sub"), ".metro_sideline").unwrap();
        assert_eq!(nested.sideline_id().unwrap(), entry.id);
        assert_eq!(nested.head().unwrap(), head);
        assert!(nested.fsck().unwrap().ok());
        drop(nested);
        assert!(matches!(
            target_repo.import_sideline("sub", &export_pack),
            Err(CoreError::SidelineExists(_))
        ));

        let mount = target_repo.merge_sideline("sub").unwrap();
        assert_eq!(mount.path, "sub");
        assert_eq!(mount.head, head);
        assert!(target.0.join("sub").join("a.txt").is_file());
    }

    #[test]
    fn import_sideline_restores_a_removed_sideline() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let entry = repo.add_sideline("sub").unwrap();
        repo.pack_sideline("sub").unwrap();
        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        let head = nested.head().unwrap();
        drop(nested);

        repo.remove_sideline("sub", true).unwrap();
        assert!(!dir.0.join("sub").join(".metro_sideline").exists());
        let pack = dir.0.join(".metro").join("sidelines").join(&entry.id);
        let imported = repo.import_sideline("sub", &pack).unwrap();
        assert_eq!(imported.id, entry.id);

        let mount = repo.merge_sideline("sub").unwrap();
        assert_eq!(mount.head, head);
        assert!(dir.0.join("sub").join("a.txt").is_file());
    }

    #[test]
    fn import_sideline_rejects_an_incomplete_pack() {
        let source = TestDir::new();
        let mut repo = init(&source);
        write(&source, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let entry = repo.add_sideline("sub").unwrap();
        repo.pack_sideline("sub").unwrap();
        let pack = source.0.join(".metro").join("sidelines").join(&entry.id);

        let target = TestDir::new();
        let target_repo = init(&target);
        let broken = target.0.join("broken-pack");
        copy_dir_all(&pack, &broken).unwrap();
        // Remove every object: the pack no longer contains its head.
        fs::remove_dir_all(broken.join("objects")).unwrap();
        let error = target_repo.import_sideline("sub", &broken).unwrap_err();
        assert!(error.to_string().contains("missing its head"), "{error}");
        assert!(!target.0.join("sub").join(".metro_sideline").exists());
    }

    #[test]
    fn branchline_forks_sidelines() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();

        let branch = repo.add_branchline("feat", None).unwrap();
        let branch_dir = PathBuf::from(&branch.path);
        assert!(branch_dir.join("sub/.metro_sideline/config.toml").is_file());
        assert!(branch_dir.join("sub/a.txt").is_file());

        let fork = Repository::open_named(branch_dir.join("sub"), ".metro_sideline").unwrap();
        let fork_id = fork.sideline_id().unwrap();
        assert!(
            fork_id.contains('-'),
            "fork id should be composite: {fork_id}"
        );
        fs::write(branch_dir.join("sub/b.txt"), b"two\n").unwrap();
        fork.add_paths(&["b.txt".to_owned()]).unwrap();
        let fork_head = fork.commit("fork").unwrap();

        let central = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        assert_ne!(central.head().unwrap(), fork_head);
        assert!(!dir.0.join("sub/b.txt").exists());
    }

    #[test]
    fn add_branchline_writes_the_local_fork_registry() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();

        let branch = repo.add_branchline("feat", None).unwrap();
        let branch_dir = PathBuf::from(&branch.path);
        let registry = BranchlineSidelines::read(&branch_dir).unwrap();
        let entry = registry
            .sidelines
            .values()
            .next()
            .expect("fork registry entry");
        let fork = Repository::open_named(branch_dir.join("sub"), ".metro_sideline").unwrap();
        let fork_id = fork.sideline_id().unwrap();
        assert_eq!(entry.id, fork_id);
        assert_eq!(entry.path, "sub");
        assert_eq!(entry.id, format!("{}-{}", branch.line_id, entry.central_id));
        assert_eq!(
            entry.head,
            fork.head().unwrap().to_hex(),
            "registry head matches the fork"
        );
    }

    #[test]
    fn copy_branchline_gets_fresh_line_and_fork_ids() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        let source = repo.add_branchline("feat", None).unwrap();
        let source_dir = PathBuf::from(&source.path);
        let source_fork_id = Repository::open_named(source_dir.join("sub"), ".metro_sideline")
            .unwrap()
            .sideline_id()
            .unwrap();
        let suffix = source_fork_id
            .strip_prefix(&format!("{}-", source.line_id))
            .expect("fork id is prefixed with the branchline id")
            .to_owned();

        // Materialize a central fork pack so copy also renames pack directories.
        let forks = repo.fork_sidelines(&source.line_id, &source_dir).unwrap();
        repo.pack_branchline_forks(&source.line_id, &source_dir, &forks)
            .unwrap();

        let copy = repo.copy_branchline("feat", "feat-copy").unwrap();
        assert_ne!(copy.line_id, source.line_id);
        assert_eq!(copy.name, "feat-copy");
        let copy_dir = PathBuf::from(&copy.path);
        assert!(copy_dir.starts_with(repo.metro_dir().join("branches")));

        let config = BranchlineConfig::read(&copy_dir).unwrap().unwrap();
        assert_eq!(config.line_id, copy.line_id);
        assert_eq!(config.name, "feat-copy");
        assert_eq!(config.repo, "../..");

        let copy_fork = Repository::open_named(copy_dir.join("sub"), ".metro_sideline").unwrap();
        assert_eq!(
            copy_fork.sideline_id().unwrap(),
            format!("{}-{suffix}", copy.line_id)
        );

        let registry = BranchlineSidelines::read(&copy_dir).unwrap();
        assert_eq!(registry.sidelines.len(), 1);
        let entry = registry.sidelines.values().next().unwrap();
        assert_eq!(entry.id, format!("{}-{suffix}", copy.line_id));
        assert_eq!(entry.central_id, suffix);
        assert_eq!(entry.path, "sub");
        assert_eq!(entry.head, copy_fork.head().unwrap().to_hex());

        let new_pack = repo
            .metro_dir()
            .join("branchline")
            .join(&copy.line_id)
            .join("sideline")
            .join(format!("{}-{suffix}", copy.line_id));
        assert!(new_pack.is_dir());
        assert!(new_pack.join("pack.toml").is_file());

        let opened = Repository::open_branchline(&copy_dir).unwrap();
        assert_eq!(opened.line_id().to_hex(), copy.line_id);
        assert_eq!(
            opened.head().unwrap(),
            repo.line_head(LineId::from_hex(&source.line_id).unwrap())
                .unwrap()
        );
        assert_eq!(repo.list_branchlines().unwrap().len(), 2);

        // An explicit absolute destination under .metro/branches is accepted.
        let explicit = repo.metro_dir().join("branches").join("feat-explicit");
        let copied = repo
            .copy_branchline("feat", explicit.to_str().unwrap())
            .unwrap();
        assert_eq!(copied.name, "feat-explicit");
        assert!(explicit.join(".metro_branchline/branchline.toml").is_file());
    }

    #[test]
    fn copy_branchline_refuses_unknown_and_non_empty_destinations() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.add_branchline("feat", None).unwrap();

        let error = repo.copy_branchline("nope", "copy").unwrap_err();
        assert!(format!("{error}").contains("unknown branchline"), "{error}");

        let occupied = repo.metro_dir().join("branches").join("occupied");
        fs::create_dir_all(&occupied).unwrap();
        fs::write(occupied.join("keep.txt"), b"keep\n").unwrap();
        let error = repo.copy_branchline("feat", "occupied").unwrap_err();
        assert!(format!("{error}").contains("not empty"), "{error}");

        // An existing empty directory is allowed.
        fs::create_dir_all(repo.metro_dir().join("branches").join("empty")).unwrap();
        assert!(repo.copy_branchline("feat", "empty").is_ok());
        assert!(repo.copy_branchline("feat", "feat").is_err());
    }

    #[test]
    fn adopt_branchline_assigns_fresh_line_for_a_copied_checkout() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        let source = repo.add_branchline("feat", None).unwrap();
        let source_dir = PathBuf::from(&source.path);

        let adopt_dir = repo.metro_dir().join("branches").join("feat-adopt");
        copy_dir_all(&source_dir, &adopt_dir).unwrap();
        let copied_config = BranchlineConfig::read(&adopt_dir).unwrap().unwrap();
        assert_eq!(copied_config.line_id, source.line_id);
        assert_eq!(copied_config.name, "feat");

        let source_fork_id = Repository::open_named(adopt_dir.join("sub"), ".metro_sideline")
            .unwrap()
            .sideline_id()
            .unwrap();
        let suffix = source_fork_id
            .strip_prefix(&format!("{}-", source.line_id))
            .expect("fork id is prefixed with the branchline id")
            .to_owned();

        let adopted = repo.adopt_branchline("feat-adopt", &adopt_dir).unwrap();
        assert_ne!(adopted.line_id, source.line_id);
        let config = BranchlineConfig::read(&adopt_dir).unwrap().unwrap();
        assert_eq!(config.line_id, adopted.line_id);
        assert_eq!(config.name, "feat-adopt");
        assert_eq!(
            Repository::open_named(adopt_dir.join("sub"), ".metro_sideline")
                .unwrap()
                .sideline_id()
                .unwrap(),
            format!("{}-{suffix}", adopted.line_id)
        );
        let registry = BranchlineSidelines::read(&adopt_dir).unwrap();
        assert_eq!(registry.sidelines.len(), 1);
        assert_eq!(
            registry.sidelines.values().next().unwrap().id,
            format!("{}-{suffix}", adopted.line_id)
        );
        assert_eq!(repo.list_branchlines().unwrap().len(), 2);

        // Registering the same checkout again is refused, as is a name that
        // does not match the checkout directory.
        assert!(repo.adopt_branchline("feat-adopt", &adopt_dir).is_err());
        assert!(repo.adopt_branchline("other", &adopt_dir).is_err());

        let plain = repo.metro_dir().join("branches").join("plain");
        fs::create_dir_all(&plain).unwrap();
        let error = repo.adopt_branchline("plain", &plain).unwrap_err();
        assert!(format!("{error}").contains("not a branchline"), "{error}");
    }

    #[test]
    fn gc_pack_writes_a_pack_and_keeps_loose_objects() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        let head = commit_files(&repo, "first");
        let loose_before = repo.store().list_loose_object_ids().unwrap();

        let report = repo.pack_all(false).unwrap();
        assert_eq!(report.loose_objects, loose_before.len());
        assert_eq!(report.packed_objects, loose_before.len());
        assert_eq!(report.pack_id.len(), 32);
        assert!(!report.pack_id.is_empty());

        // Loose objects are kept.
        assert_eq!(
            repo.store().list_loose_object_ids().unwrap().len(),
            loose_before.len()
        );
        let (packs, packed) = repo.store().pack_summary().unwrap();
        assert_eq!(packs, 1);
        assert_eq!(packed, loose_before.len());
        assert!(repo.fsck().unwrap().ok());
        assert_eq!(repo.ref_state().unwrap().head, head);
    }

    #[test]
    fn packed_objects_remain_readable_after_loose_removal() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();

        for id in repo.store().list_loose_object_ids().unwrap() {
            std::fs::remove_file(repo.store().object_path(id)).unwrap();
        }
        repo.store().reload_packs().unwrap();
        assert!(repo.store().list_loose_object_ids().unwrap().is_empty());

        let report = repo.fsck().unwrap();
        assert!(report.ok(), "errors: {:?}", report.errors);
        assert!(report.unreachable.is_empty());

        // A new commit still works while older objects live only in the pack.
        write(&dir, "a.txt", "two\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("second").unwrap();
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn gc_pack_reports_a_corrupt_pack_to_fsck() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let pack = std::fs::read_dir(repo.store().packs_dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pack"))
            .unwrap();
        let mut bytes = std::fs::read(&pack).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&pack, bytes).unwrap();
        repo.store().reload_packs().unwrap();

        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report.errors.iter().any(|issue| issue.code == "pack"));
    }

    #[test]
    fn gc_pack_is_incremental_and_idempotent() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let first = repo.pack_all(false).unwrap();
        assert!(first.packed_objects > 0);

        // Nothing new to pack: no second pack, no error.
        let second = repo.pack_all(false).unwrap();
        assert_eq!(second.packed_objects, 0);
        assert_eq!(second.pack_id, "");
        assert_eq!(repo.store().pack_summary().unwrap().0, 1);

        // A new commit leaves a loose object that the next run packs.
        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();
        repo.commit("second").unwrap();
        let third = repo.pack_all(false).unwrap();
        assert!(third.packed_objects > 0);
        assert_eq!(repo.store().pack_summary().unwrap().0, 2);

        // Loose objects are still present after every run.
        assert!(!repo.store().list_loose_object_ids().unwrap().is_empty());
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn gc_pack_refuses_to_pack_a_corrupt_loose_object() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let id = repo.store().list_loose_object_ids().unwrap()[0];
        let path = repo.store().object_path(id);
        let mut bytes = std::fs::read(&path).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        std::fs::write(&path, bytes).unwrap();

        assert!(repo.pack_all(false).is_err());
        assert_eq!(repo.store().pack_summary().unwrap().0, 0);
    }

    #[test]
    fn prune_packed_removes_loose_duplicates_and_keeps_reads_working() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "first");
        let ids = repo.store().list_loose_object_ids().unwrap();
        repo.pack_all(false).unwrap();

        // fsck points at the duplicates until they are pruned.
        let before = repo.fsck().unwrap();
        assert!(before.ok(), "errors: {:?}", before.errors);
        assert!(before
            .warnings
            .iter()
            .any(|warning| warning.contains("both loose and packed")));

        let report = repo.prune_packed(false).unwrap();
        assert_eq!(report.loose_objects, ids.len());
        assert_eq!(report.candidates, ids.len());
        assert_eq!(report.removed, ids.len());
        assert!(report.unverified.is_empty());
        assert!(report.busy.is_empty());
        assert!(repo.store().list_loose_object_ids().unwrap().is_empty());

        // Everything still resolves through the pack.
        for id in &ids {
            assert!(repo.store().exists(*id));
            repo.store().read(*id).unwrap();
        }
        let report = repo.fsck().unwrap();
        assert!(report.ok(), "errors: {:?}", report.errors);
        assert!(report.unreachable.is_empty());
        assert!(!report
            .warnings
            .iter()
            .any(|warning| warning.contains("both loose and packed")));

        // A following commit (reading trees/blobs from the pack) still works.
        write(&dir, "a.txt", "three\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("second").unwrap();
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn prune_packed_keeps_loose_objects_that_are_not_packed() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let packed = repo.store().packed_ids().unwrap();

        // A new commit only exists as loose objects.
        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();
        repo.commit("second").unwrap();
        let loose_after_commit = repo.store().list_loose_object_ids().unwrap();
        let expected: Vec<ObjectId> = loose_after_commit
            .iter()
            .filter(|id| !packed.contains(id))
            .copied()
            .collect();
        assert!(!expected.is_empty());

        let report = repo.prune_packed(false).unwrap();
        assert_eq!(report.removed, packed.len());
        assert_eq!(repo.store().list_loose_object_ids().unwrap(), expected);
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn prune_packed_uses_any_valid_pack_copy() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        write(&dir, "c.txt", "three\n");
        commit_files(&repo, "first");
        let ids = repo.store().list_loose_object_ids().unwrap();

        // Two overlapping packs built directly, so the same id can live in both.
        let store = repo.store();
        let mut first = vec![ids[0], ids[1], ids[2]];
        let mut second = vec![ids[0], ids[3], ids[4]];
        first.sort();
        second.sort();
        for ids in [&first, &second] {
            metro_vrw::pack::write_pack(&store.packs_dir(), ids, |id| {
                Ok(fs::read(store.object_path(id))?)
            })
            .unwrap();
        }
        store.reload_packs().unwrap();
        assert_eq!(store.pack_summary().unwrap().0, 2);
        assert_eq!(store.pack_summary().unwrap().1, 5);
        assert!(repo.fsck().unwrap().ok());

        let report = repo.prune_packed(false).unwrap();
        assert_eq!(report.removed, 5);
        assert!(repo.store().list_loose_object_ids().unwrap().is_empty());
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn prune_packed_keeps_loose_copies_when_the_pack_is_corrupt() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let ids = repo.store().list_loose_object_ids().unwrap();
        repo.pack_all(false).unwrap();
        let pack = fs::read_dir(repo.store().packs_dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pack"))
            .unwrap();
        let mut bytes = fs::read(&pack).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&pack, bytes).unwrap();

        let report = repo.prune_packed(false).unwrap();
        assert_eq!(report.candidates, 0);
        assert_eq!(report.removed, 0);
        assert_eq!(repo.store().list_loose_object_ids().unwrap(), ids);

        // fsck still reports the broken pack.
        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report.errors.iter().any(|issue| issue.code == "pack"));
    }

    #[test]
    fn prune_packed_is_idempotent_and_resumable() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let ids = repo.store().list_loose_object_ids().unwrap();

        // Simulate a crash after deleting only the first object.
        fs::remove_file(repo.store().object_path(ids[0])).unwrap();
        let report = repo.prune_packed(false).unwrap();
        assert_eq!(report.removed, ids.len() - 1);
        assert!(repo.store().list_loose_object_ids().unwrap().is_empty());

        let again = repo.prune_packed(false).unwrap();
        assert_eq!(again.loose_objects, 0);
        assert_eq!(again.removed, 0);
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn prune_packed_does_not_delete_when_dry_run() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let ids = repo.store().list_loose_object_ids().unwrap();

        let report = repo.prune_packed(true).unwrap();
        assert_eq!(report.candidates, ids.len());
        assert_eq!(report.removed, 0);
        assert_eq!(repo.store().list_loose_object_ids().unwrap(), ids);
    }

    #[test]
    fn prune_packed_waits_for_a_reader_then_succeeds() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();

        let metro_dir = repo.store().metro_dir().to_path_buf();
        let reader = std::thread::spawn(move || {
            let lock = metro_storage::pack::PackLock::acquire_shared(&metro_dir).unwrap();
            std::thread::sleep(std::time::Duration::from_millis(150));
            drop(lock);
        });
        std::thread::sleep(std::time::Duration::from_millis(20));
        let report = repo
            .with_lock_timeout(std::time::Duration::from_secs(5))
            .prune_packed(false)
            .unwrap();
        reader.join().unwrap();
        assert!(report.removed > 0);
    }

    #[test]
    fn prune_packed_fails_fast_when_a_reader_never_releases() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let ids = repo.store().list_loose_object_ids().unwrap();

        let reader =
            metro_storage::pack::PackLock::acquire_shared(repo.store().metro_dir()).unwrap();
        let impatient = Repository::open(dir.0.as_path())
            .unwrap()
            .with_lock_timeout(std::time::Duration::from_millis(50));
        let error = impatient.prune_packed(false).unwrap_err();
        assert!(matches!(error, CoreError::Storage(StorageError::LockBusy)));
        // Nothing was deleted.
        assert_eq!(repo.store().list_loose_object_ids().unwrap(), ids);
        drop(reader);
        assert!(repo.prune_packed(false).unwrap().removed > 0);
    }

    #[test]
    fn reads_wait_for_prune_to_release_the_exclusive_lock() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let blob = repo.read_index().unwrap().entries()[0].blob_id;
        // Make the read go through the pack so it needs the shared lock.
        fs::remove_file(repo.store().object_path(blob)).unwrap();

        let store = repo.store();
        store.drop_packs();
        let exclusive =
            metro_storage::pack::PackLock::try_acquire_exclusive(store.metro_dir()).unwrap();

        let (sender, receiver) = std::sync::mpsc::channel();
        let metro_dir = store.metro_dir().to_path_buf();
        let handle = std::thread::spawn(move || {
            let store = ObjectStore::new(metro_dir, 1 << 20);
            let result = store.read(blob).is_ok();
            sender.send(result).unwrap();
        });
        // The reader must block while the maintenance lock is held.
        std::thread::sleep(std::time::Duration::from_millis(100));
        assert!(receiver.try_recv().is_err());
        drop(exclusive);
        assert!(receiver
            .recv_timeout(std::time::Duration::from_secs(5))
            .unwrap());
        handle.join().unwrap();
    }

    #[test]
    fn checkout_and_log_read_from_the_pack_after_prune() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "nested/b.txt", "two\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        repo.prune_packed(false).unwrap();
        assert!(repo.store().list_loose_object_ids().unwrap().is_empty());

        // Dirty the worktree, then restore it from packed trees/blobs.
        write(&dir, "a.txt", "changed\n");
        repo.checkout_force("HEAD").unwrap();
        assert_eq!(
            std::fs::read_to_string(dir.0.join("a.txt")).unwrap(),
            "one\n"
        );
        assert_eq!(
            std::fs::read_to_string(dir.0.join("nested/b.txt")).unwrap(),
            "two\n"
        );

        let log = repo.log(10).unwrap();
        assert_eq!(log.len(), 1);
        match repo.read_object(log[0].id).unwrap() {
            Object::Commit(commit) => assert!(commit.message().contains("first")),
            other => panic!("expected a commit, got {:?}", other.object_type()),
        }
        assert!(repo.fsck().unwrap().ok());
    }

    #[cfg(windows)]
    #[test]
    fn prune_packed_keeps_objects_whose_loose_file_is_busy() {
        use std::os::windows::fs::OpenOptionsExt;

        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let ids = repo.store().list_loose_object_ids().unwrap();
        let path = repo.store().object_path(ids[0]);

        // A reader holding the file without FILE_SHARE_DELETE blocks deletion.
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(&path)
            .unwrap();
        let report = repo.prune_packed(false).unwrap();
        assert_eq!(report.busy, vec![ids[0]]);
        assert_eq!(report.removed, ids.len() - 1);
        assert!(path.is_file());
        drop(held);

        // Once the handle is gone, a retry finishes the job.
        let again = repo.prune_packed(false).unwrap();
        assert_eq!(again.removed, 1);
        assert!(repo.store().list_loose_object_ids().unwrap().is_empty());
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn compact_packs_merges_and_deduplicates() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "first");
        let ids = repo.store().list_loose_object_ids().unwrap();
        assert!(ids.len() >= 4);

        let store = repo.store();
        for subset in [&ids[..3], &ids[2..]] {
            metro_vrw::pack::write_pack(&store.packs_dir(), subset, |id| {
                Ok(fs::read(store.object_path(id))?)
            })
            .unwrap();
        }
        store.reload_packs().unwrap();
        assert_eq!(store.pack_summary().unwrap(), (2, ids.len()));

        let report = repo.compact_packs(false).unwrap();
        assert_eq!(report.old_packs, 2);
        assert_eq!(report.objects_before, ids.len());
        assert_eq!(report.objects_after, ids.len());
        assert_eq!(report.removed_duplicates, 1);
        assert_eq!(report.retired, 4);
        assert_eq!(repo.store().pack_summary().unwrap().0, 1);

        // One pack + one index remain.
        let files: Vec<String> = fs::read_dir(repo.store().packs_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|entry| entry.path().is_file())
            .map(|entry| entry.file_name().to_string_lossy().into_owned())
            .collect();
        assert_eq!(files.len(), 2, "{files:?}");

        // Loose copies are untouched, and everything still reads.
        assert_eq!(repo.store().list_loose_object_ids().unwrap(), ids);
        assert!(repo.fsck().unwrap().ok());
        write(&dir, "a.txt", "three\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("second").unwrap();
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn compact_packs_is_idempotent_and_needs_two_packs() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();

        let report = repo.compact_packs(false).unwrap();
        assert_eq!(report.old_packs, 1);
        assert_eq!(report.retired, 0);
        assert_eq!(report.pack_id, "");

        // A second, disjoint pack makes compaction meaningful.
        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();
        repo.commit("second").unwrap();
        repo.pack_all(false).unwrap();
        assert_eq!(repo.store().pack_summary().unwrap().0, 2);

        let report = repo.compact_packs(false).unwrap();
        assert_eq!(report.old_packs, 2);
        assert_eq!(report.retired, 4);
        assert_eq!(repo.store().pack_summary().unwrap().0, 1);

        // Running it again is a no-op.
        let again = repo.compact_packs(false).unwrap();
        assert_eq!(again.old_packs, 1);
        assert_eq!(again.retired, 0);
        assert!(repo.fsck().unwrap().ok());
    }

    /// Decode the only index under `packs/` (test helper for compact tests).
    fn sole_pack_index(packs_dir: &Path) -> metro_storage::pack::PackIndex {
        let mut index_paths: Vec<PathBuf> = fs::read_dir(packs_dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "idx"))
            .collect();
        assert_eq!(index_paths.len(), 1, "{index_paths:?}");
        let index_path = index_paths.remove(0);
        let pack_len = fs::metadata(index_path.with_extension("pack"))
            .unwrap()
            .len();
        metro_storage::pack::PackIndex::decode(&fs::read(&index_path).unwrap(), pack_len).unwrap()
    }

    #[test]
    fn compact_packs_preserves_v2_deltas() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let mut base = vec![0u8; 64 * 1024];
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for byte in &mut base {
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1);
            *byte = (state >> 33) as u8;
        }
        fs::write(dir.0.join("a.bin"), &base).unwrap();
        commit_files(&repo, "first");
        repo.pack_all_with_delta(false, true).unwrap();

        let mut changed = base.clone();
        for byte in &mut changed[1000..1100] {
            *byte ^= 0x5a;
        }
        fs::write(dir.0.join("a.bin"), &changed).unwrap();
        repo.stage_file("a.bin").unwrap();
        repo.commit("second").unwrap();
        repo.pack_all_with_delta(false, true).unwrap();
        assert_eq!(repo.store().pack_summary().unwrap().0, 2);

        // Preserve: a v2 input must not be silently downgraded to v1.
        let report = repo.compact_packs(false).unwrap();
        assert!(report.delta);
        assert_eq!(report.old_packs, 2);
        assert_eq!(repo.store().pack_summary().unwrap().0, 1);
        let index = sole_pack_index(&repo.store().packs_dir());
        assert_eq!(index.version, metro_storage::pack::INDEX_VERSION_V2);
        assert!(
            index.entries.iter().any(|entry| entry.is_delta()),
            "compact dropped every delta"
        );
        assert!(repo.fsck().unwrap().ok());
        assert_eq!(
            fs::read(dir.0.join("a.bin")).unwrap(),
            changed,
            "compaction must not change the worktree"
        );
    }

    #[test]
    fn compact_packs_with_delta_off_writes_v1() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all_with_delta(false, true).unwrap();
        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();
        repo.commit("second").unwrap();
        repo.pack_all_with_delta(false, true).unwrap();
        assert_eq!(repo.store().pack_summary().unwrap().0, 2);

        let report = repo
            .compact_packs_with_delta(false, DeltaMode::Off)
            .unwrap();
        assert!(!report.delta);
        let index = sole_pack_index(&repo.store().packs_dir());
        assert_eq!(index.version, metro_storage::pack::INDEX_VERSION_V1);
        assert!(index.entries.iter().all(|entry| !entry.is_delta()));
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn compact_packs_refuses_a_corrupt_pack() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let ids = repo.store().list_loose_object_ids().unwrap();
        let store = repo.store();
        for subset in [&ids[..2], &ids[2..]] {
            metro_vrw::pack::write_pack(&store.packs_dir(), subset, |id| {
                Ok(fs::read(store.object_path(id))?)
            })
            .unwrap();
        }
        store.reload_packs().unwrap();

        let pack = fs::read_dir(repo.store().packs_dir())
            .unwrap()
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .find(|path| path.extension().and_then(|ext| ext.to_str()) == Some("pack"))
            .unwrap();
        let mut bytes = fs::read(&pack).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(&pack, bytes).unwrap();

        assert!(repo.compact_packs(false).is_err());
        // Both packs are still there (plus the corrupt one).
        assert_eq!(
            fs::read_dir(repo.store().packs_dir())
                .unwrap()
                .filter_map(Result::ok)
                .filter(
                    |entry| entry.path().extension().and_then(|ext| ext.to_str()) == Some("pack")
                )
                .count(),
            2
        );
        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report.errors.iter().any(|issue| issue.code == "pack"));
    }

    #[test]
    fn pack_all_with_parallel_workers_packs_everything() {
        let dir = TestDir::new();
        let repo = init(&dir).with_workers(8);
        for index in 0..200 {
            write(
                &dir,
                &format!("d{}/f{index}.txt", index % 10),
                &format!("{index}\n"),
            );
        }
        commit_files(&repo, "many");
        let ids = repo.store().list_loose_object_ids().unwrap();
        let report = repo.pack_all(false).unwrap();
        assert_eq!(report.packed_objects, ids.len());
        assert_eq!(repo.store().pack_summary().unwrap().1, ids.len());
        assert!(repo.fsck().unwrap().ok());
        repo.prune_packed(false).unwrap();
        assert!(repo.store().list_loose_object_ids().unwrap().is_empty());
        assert!(repo.fsck().unwrap().ok());
    }

    #[cfg(unix)]
    #[test]
    fn status_reports_a_symlinked_file_as_modified() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        fs::remove_file(dir.0.join("a.txt")).unwrap();
        std::os::unix::fs::symlink("/etc/passwd", dir.0.join("a.txt")).unwrap();

        let status = repo.status().unwrap();
        assert!(status
            .unstaged
            .iter()
            .any(|entry| entry.path == "a.txt" && entry.kind == ChangeKind::Modified));
    }

    #[cfg(unix)]
    #[test]
    fn status_reports_a_tracked_file_under_a_symlinked_directory_as_deleted() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");

        let outside = std::env::temp_dir().join(format!(
            "metro-status-outside-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&outside).unwrap();
        fs::remove_dir_all(dir.0.join("sub")).unwrap();
        std::os::unix::fs::symlink(&outside, dir.0.join("sub")).unwrap();

        // The walk never descends into a symlinked directory, so the tracked
        // file is reported deleted. The link itself is not offered as an
        // untracked candidate because metro cannot store symlinks; `add`
        // warns and skips it instead.
        let status = repo.status().unwrap();
        assert!(status
            .unstaged
            .iter()
            .any(|entry| entry.path == "sub/a.txt" && entry.kind == ChangeKind::Deleted));
        assert!(!status.untracked.iter().any(|path| path == "sub"));
        assert!(!outside.join("a.txt").exists());
        let _ = fs::remove_dir_all(outside);
    }

    #[test]
    fn checkout_worktree_is_identical_for_any_worker_count() {
        let dir = TestDir::new();
        let mut repo = init(&dir).with_workers(1);
        for index in 0..120 {
            write(&dir, &format!("d{}/f{index}.txt", index % 12), "v1\n");
        }
        commit_files(&repo, "v1");
        let v1 = repo.ref_state().unwrap().head;
        for index in 0..120 {
            write(&dir, &format!("d{}/f{index}.txt", index % 12), "v2\n");
        }
        let v2 = commit_files(&repo, "v2");

        let read_all = |dir: &TestDir| -> Vec<(String, String)> {
            let mut out = Vec::new();
            for d in 0..12 {
                for index in 0..10 {
                    let name = format!("d{}/f{}.txt", d, d + index * 12);
                    if let Ok(text) = fs::read_to_string(dir.0.join(&name)) {
                        out.push((name, text));
                    }
                }
            }
            out.sort();
            out
        };

        let mut expected: Option<Vec<(String, String)>> = None;
        for workers in [1usize, 2, 4, 8, 16] {
            repo = Repository::open(dir.0.as_path())
                .unwrap()
                .with_workers(workers)
                .with_lock_timeout(Duration::from_secs(5));
            repo.checkout_force(&v1.to_hex()).unwrap();
            let first = read_all(&dir);
            assert!(
                first.iter().all(|(_, text)| text == "v1\n"),
                "workers={workers} produced wrong v1 content"
            );
            repo.checkout_force(&v2.to_hex()).unwrap();
            let second = read_all(&dir);
            assert!(
                second.iter().all(|(_, text)| text == "v2\n"),
                "workers={workers} produced wrong v2 content"
            );
            if let Some(expected) = &expected {
                assert_eq!(&first, expected, "workers={workers} v1 differs");
            }
            // The index differs only in its written_at timestamp, so compare
            // the entry set instead of raw bytes.
            let entries: Vec<String> = repo
                .read_index()
                .unwrap()
                .entries()
                .iter()
                .map(|entry| format!("{} {} {}", entry.path, entry.blob_id, entry.size))
                .collect();
            assert_eq!(entries.len(), 120, "workers={workers} index entry count");
            if expected.is_none() {
                expected = Some(first);
            }
        }
        assert!(repo.fsck().unwrap().ok());
    }

    #[cfg(feature = "fault")]
    #[test]
    fn checkout_write_failure_leaves_the_index_unchanged() {
        use metro_test_support::{install, FaultPoint};
        use std::rc::Rc;

        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "v1");
        let v1 = repo.ref_state().unwrap().head;
        write(&dir, "a.txt", "one v2\n");
        write(&dir, "b.txt", "two v2\n");
        repo.stage_file("a.txt").unwrap();
        repo.stage_file("b.txt").unwrap();
        let v2 = repo.commit("v2").unwrap();
        let index_before = fs::read(repo.index_path()).unwrap();

        let plan = install(FaultPoint::AtomicWriteBeforeRename);
        let result = repo.checkout_force(&v1.to_hex());
        metro_test_support::clear();
        let _plan: Rc<_> = plan;

        assert!(
            result.is_err(),
            "injected rename failure must abort checkout"
        );
        assert_eq!(
            fs::read(repo.index_path()).unwrap(),
            index_before,
            "index must not change when a file write fails"
        );
        assert_eq!(repo.ref_state().unwrap().head, v2);
        assert!(repo.fsck().unwrap().ok());

        // A retry without the injector completes.
        repo.checkout_force(&v1.to_hex()).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "one\n");
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn gc_removes_unreachable_and_keeps_reachable_objects() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let head = commit_files(&repo, "first");
        repo.create_tag("v1", None).unwrap();
        let orphan = repo
            .store()
            .write(&Object::Blob(Blob::new(b"orphan".to_vec())))
            .unwrap();

        let report = repo.gc(true).unwrap();
        assert!(report.unreachable.contains(&orphan));
        assert!(repo.store().exists(orphan));

        let report = repo.gc(false).unwrap();
        assert_eq!(report.removed, 1);
        assert!(!repo.store().exists(orphan));
        assert!(repo.store().exists(head));
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn gc_with_options_reports_only_and_honours_grace() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let orphan = repo
            .store()
            .write(&Object::Blob(Blob::new(b"orphan".to_vec())))
            .unwrap();

        // Default options: report only, nothing is deleted.
        let report = repo.gc_with_options(GcOptions::default()).unwrap();
        assert!(report.unreachable.contains(&orphan));
        assert_eq!(report.removed, 0);
        assert_eq!(report.grace_days, 14);
        assert!(!report.pruned && report.dry_run);
        assert!(repo.store().exists(orphan));

        // Prune with grace: the object was just written, so it is kept.
        let options = GcOptions {
            prune: true,
            ..GcOptions::default()
        };
        let report = repo.gc_with_options(options).unwrap();
        assert_eq!(report.removed, 0);
        assert_eq!(report.kept_loose, 1);
        assert!(report.pruned && !report.dry_run);
        assert!(repo.store().exists(orphan));

        // Prune with --force ignores age.
        let options = GcOptions {
            prune: true,
            force: true,
            ..GcOptions::default()
        };
        let report = repo.gc_with_options(options).unwrap();
        assert_eq!(report.removed_loose, 1);
        assert_eq!(report.kept_loose, 0);
        assert!(!repo.store().exists(orphan));
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn gc_sidelines_keeps_reachable_and_removes_an_orphan() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        repo.add_sideline("sub").unwrap();
        repo.pack_sideline("sub").unwrap();

        // Commit inside the sideline, then reset past it: the commit, its tree
        // and its blob are now unreachable in the sideline's own store.
        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        let base = nested.head().unwrap();
        write(&dir, "sub/b.txt", "orphan\n");
        nested.add_paths(&["b.txt".to_owned()]).unwrap();
        let orphan = nested.commit("orphan").unwrap();
        nested.reset_hard(&base.to_hex()).unwrap();
        let reachable = nested.head().unwrap();
        assert!(nested.store().exists(orphan));

        let report = repo.gc_sidelines(true).unwrap();
        assert!(report.dry_run);
        assert_eq!(report.removed, 0);
        assert_eq!(report.sidelines.len(), 1);
        let entry = &report.sidelines[0];
        assert_eq!(entry.path, "sub");
        assert!(entry.unreachable.contains(&orphan), "{entry:?}");
        assert!(
            nested.store().exists(orphan),
            "gc --sidelines --dry-run deleted an object"
        );

        let report = repo.gc_sidelines(false).unwrap();
        assert!(!report.dry_run);
        assert_eq!(report.removed, report.sidelines[0].removed);
        assert!(report.removed > 0, "{report:?}");
        assert!(!nested.store().exists(orphan));
        assert!(nested.store().exists(reachable));
        assert!(nested.fsck_all_lines().unwrap().ok());
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn gc_prune_removes_objects_older_than_the_grace_window() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let orphan = repo
            .store()
            .write(&Object::Blob(Blob::new(b"old orphan".to_vec())))
            .unwrap();
        let path = repo.store().object_path(orphan);
        let file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.set_modified(SystemTime::now() - Duration::from_secs(30 * 86_400))
            .unwrap();
        drop(file);

        let options = GcOptions {
            prune: true,
            ..GcOptions::default()
        };
        let report = repo.gc_with_options(options).unwrap();
        assert_eq!(report.removed_loose, 1, "{report:?}");
        assert_eq!(report.kept_loose, 0);
        assert!(!repo.store().exists(orphan));
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn gc_keeps_objects_staged_in_the_index() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "one");
        write(&dir, "orphan.txt", "orphan\n");
        repo.stage_file("orphan.txt").unwrap();

        let report = repo.gc(false).unwrap();
        assert_eq!(report.removed, 0, "gc removed a staged blob");
        let check = repo.fsck().unwrap();
        assert!(check.ok(), "fsck errors: {:?}", check.errors);
    }

    #[test]
    fn gc_keeps_tombstoned_line_objects() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");

        let meta = repo.add_line("feature", None).unwrap();
        let feature_id = LineId::from_hex(&meta.id).unwrap();
        let feature = repo.select_line(feature_id).unwrap();
        write(&dir, "b.txt", "two\n");
        let feature_head = commit_files(&feature, "second");

        let central = Repository::open(dir.0.as_path()).unwrap();
        central.end_line("feature", "done", false).unwrap();
        central.gc(false).unwrap();

        assert!(central.store().exists(feature_head));
        assert!(central.fsck_all_lines().unwrap().ok());
    }

    fn analyze_repo(repo: &Repository) -> crate::reachability::Reachability {
        let (lines, tags, tombstones, pins, sessions) = repo.reachability_inputs().unwrap();
        let inputs = crate::reachability::RootInputs {
            lines: &lines,
            tags: &tags,
            tombstones: &tombstones,
            pins: &pins,
            sessions: &sessions,
        };
        crate::reachability::analyze(
            repo.store(),
            repo.metro_dir(),
            &inputs,
            repo.config().max_path_bytes,
        )
    }

    /// G8: unreachable *packed* objects are dropped by republishing the
    /// reachable subset, and the reachable set is identical before and after.
    #[test]
    fn gc_removes_unreachable_packed_objects_and_preserves_the_keep_set() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let head = commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let orphan = repo
            .store()
            .write(&Object::Blob(Blob::new(b"orphan".to_vec())))
            .unwrap();
        repo.pack_all(false).unwrap();
        assert!(repo.store().contains_packed(orphan).unwrap());

        let before = analyze_repo(&repo);
        assert!(before.ok(), "errors: {:?}", before.errors);
        assert!(before.reachable.contains(&head));
        assert!(!before.reachable.contains(&orphan));

        let report = repo.gc(false).unwrap();
        assert_eq!(report.packed_unreachable, 1);
        assert_eq!(report.removed_packed, 1);
        // `gc --pack` keeps loose copies, so the orphan's loose duplicate is
        // removed too.
        assert_eq!(report.removed_loose, 1);
        assert!(report.repacked_objects >= 3, "{report:?}");
        // The reachable subset is identical to the first pack, so publish is a
        // no-op and only the orphan's pack is retired.
        assert!(report.retired_packs >= 1, "{report:?}");
        assert_eq!(repo.store().pack_summary().unwrap().0, 1);
        assert!(!report.dry_run);

        assert!(!repo.store().exists(orphan));
        assert!(repo.store().exists(head));
        let after = analyze_repo(&repo);
        assert!(after.ok(), "errors: {:?}", after.errors);
        assert_eq!(after.reachable, before.reachable);
        for id in &after.reachable {
            assert!(repo.store().exists(*id), "{id} disappeared");
        }
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    /// G8-1: a dry run reports loose/packed candidates and the planned retire
    /// count without changing anything.
    #[test]
    fn gc_dry_run_reports_packed_breakdown_without_deleting() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let orphan = repo
            .store()
            .write(&Object::Blob(Blob::new(b"orphan".to_vec())))
            .unwrap();
        repo.pack_all(false).unwrap();

        let report = repo.gc(true).unwrap();
        assert_eq!(report.packed_unreachable, 1);
        assert_eq!(report.loose_unreachable, 1);
        assert_eq!(report.removed_packed, 0);
        assert_eq!(report.retired_packs, report.packs_before);
        assert!(report.dry_run);
        assert!(
            repo.store().exists(orphan),
            "dry run deleted a packed object"
        );
    }

    /// G8: with no reachable packed objects, no pack is written, every pack is
    /// retired, and reachable loose objects stay.
    #[test]
    fn gc_retires_all_packs_when_no_packed_object_is_reachable() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        repo.prune_packed(false).unwrap();

        // A fresh root that shares nothing with the packed history.
        let tree = metro_domain::Tree::new(Vec::new()).unwrap();
        let tree_id = repo.store().write(&Object::Tree(tree)).unwrap();
        let identity = Identity::new("Test", "test@example.com", 1, 0);
        let commit = Commit::new(
            Vec::new(),
            tree_id,
            identity.clone(),
            identity,
            "fresh",
            repo.line_id(),
        )
        .unwrap();
        let commit_id = repo.store().write(&Object::Commit(commit)).unwrap();
        let reference = repo.ref_state().unwrap();
        repo.refs()
            .write(
                Some(reference),
                crate::refs::Ref {
                    head: commit_id,
                    generation: reference.generation + 1,
                },
            )
            .unwrap();
        // The index still describes the old commit's files; rebuild it so the
        // old history really is unreachable.
        repo.rebuild_index_from_head().unwrap();

        let report = repo.gc(false).unwrap();
        assert!(report.packed_unreachable > 0);
        assert_eq!(report.repacked_objects, 0);
        assert_eq!(report.packs_before, 1);
        assert_eq!(report.retired_packs, 1);
        assert_eq!(repo.store().pack_summary().unwrap().0, 0);
        assert!(
            repo.store().exists(commit_id),
            "reachable loose object removed"
        );
        assert!(repo.store().exists(tree_id));
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    /// G8: a loose-only orphan does not rewrite or retire packs.
    #[test]
    fn gc_without_packed_unreachable_leaves_packs_alone() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        repo.pack_all(false).unwrap();
        let orphan = repo
            .store()
            .write(&Object::Blob(Blob::new(b"loose orphan".to_vec())))
            .unwrap();

        let report = repo.gc(false).unwrap();
        assert_eq!(report.removed_loose, 1);
        assert_eq!(report.removed_packed, 0);
        assert_eq!(report.repacked_objects, 0);
        assert_eq!(report.retired_packs, 0);
        assert!(!repo.store().exists(orphan));
    }

    fn merge_setup(dir: &TestDir) -> (Repository, ObjectId, ObjectId, ObjectId) {
        let repo = init(dir);
        write(dir, "a.txt", "base-a\n");
        write(dir, "b.txt", "base-b\n");
        let base = commit_files(&repo, "base");
        let meta = repo.add_line("feature", None).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        write(dir, "a.txt", "feature-a\n");
        let feature_head = commit_files(&feature, "feature change");
        repo.change_line("central", true).unwrap();
        write(dir, "b.txt", "central-b\n");
        let central_head = commit_files(&repo, "central change");
        (repo, base, central_head, feature_head)
    }

    #[test]
    fn merge_creates_a_two_parent_commit() {
        let dir = TestDir::new();
        let (repo, base, central_head, feature_head) = merge_setup(&dir);
        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Clean, "{report:?}");
        assert_eq!(report.base, base);
        let commit_id = report.commit.unwrap();
        let commit = repo.read_commit(commit_id).unwrap();
        assert_eq!(commit.parents(), &[central_head, feature_head]);
        assert_eq!(
            fs::read_to_string(dir.0.join("a.txt")).unwrap(),
            "feature-a\n"
        );
        assert_eq!(
            fs::read_to_string(dir.0.join("b.txt")).unwrap(),
            "central-b\n"
        );
        assert!(repo.merge_state().unwrap().is_none());
        assert!(repo.fsck_all_lines().unwrap().ok());
        assert!(repo.status().unwrap().staged.is_empty());
    }

    #[test]
    fn merge_fast_forwards_when_ours_did_not_move() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let meta = repo.add_line("feature", None).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        write(&dir, "b.txt", "two\n");
        let feature_head = commit_files(&feature, "feature");
        repo.change_line("central", true).unwrap();

        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::FastForward);
        assert_eq!(repo.head().unwrap(), feature_head);
        assert_eq!(fs::read_to_string(dir.0.join("b.txt")).unwrap(), "two\n");
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn merge_conflict_then_abort_restores_the_pre_merge_state() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let meta = repo.add_line("feature", None).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        write(&dir, "a.txt", "feature\n");
        write(&dir, "added.txt", "from feature\n");
        let feature_head = commit_files(&feature, "feature");
        repo.change_line("central", true).unwrap();
        fs::remove_file(dir.0.join("added.txt")).unwrap();
        write(&dir, "a.txt", "central\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        repo.commit("central").unwrap();

        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Conflicts);
        assert!(report.conflicts.iter().any(|path| path == "a.txt"));
        let merged = fs::read_to_string(dir.0.join("a.txt")).unwrap();
        assert!(merged.contains("<<<<<<< HEAD\n"), "{merged}");
        assert!(merged.contains(">>>>>>> "), "{merged}");
        assert!(dir.0.join("added.txt").is_file());
        assert!(repo.merge_state().unwrap().is_some());

        repo.merge_abort().unwrap();
        assert_eq!(
            fs::read_to_string(dir.0.join("a.txt")).unwrap(),
            "central\n"
        );
        assert!(
            !dir.0.join("added.txt").exists(),
            "abort must remove files added by the merge"
        );
        assert!(repo.merge_state().unwrap().is_none());
        assert_eq!(repo.head().unwrap(), report.ours);
        assert!(repo.status().unwrap().staged.is_empty());
        assert!(repo.fsck_all_lines().unwrap().ok());
        let _ = feature_head;
    }

    #[test]
    fn merge_conflict_blocks_commit_until_the_file_is_resolved() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let meta = repo.add_line("feature", None).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        write(&dir, "a.txt", "feature\n");
        commit_files(&feature, "feature");
        repo.change_line("central", true).unwrap();
        write(&dir, "a.txt", "central\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        repo.commit("central").unwrap();

        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Conflicts);

        // The merge result (markers) is staged; committing it must be refused.
        let error = repo.commit("bad merge").unwrap_err();
        assert!(
            format!("{error}").contains("unresolved merge conflict"),
            "{error}"
        );

        // Resolve, stage, then the merge commit is allowed and has 2 parents.
        write(&dir, "a.txt", "resolved\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        let merged = repo.commit("resolved merge").unwrap();
        let commit = repo.read_commit(merged).unwrap();
        assert_eq!(commit.parents().len(), 2);
        assert!(repo.merge_state().unwrap().is_none());
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    /// Set up `central` and `feature` diverging on `a.txt`; returns the
    /// central repo handle plus both heads (ours, theirs).
    fn merge_conflict_setup(dir: &TestDir) -> (Repository, ObjectId, ObjectId) {
        let repo = init(dir);
        write(dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let meta = repo.add_line("feature", None).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        write(dir, "a.txt", "feature\n");
        let feature_head = commit_files(&feature, "feature");
        repo.change_line("central", true).unwrap();
        write(dir, "a.txt", "central\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        let central_head = repo.commit("central").unwrap();
        (repo, central_head, feature_head)
    }

    #[test]
    fn finish_merge_without_a_merge_in_progress_errors() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");

        let error = repo.finish_merge(None, None).unwrap_err();
        assert!(matches!(error, CoreError::Config(_)), "{error:?}");
        assert!(
            error.to_string().contains("no merge in progress"),
            "{error}"
        );
    }

    #[test]
    fn finish_merge_with_unresolved_conflicts_errors() {
        let dir = TestDir::new();
        let (repo, ours, _theirs) = merge_conflict_setup(&dir);
        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Conflicts);

        let error = repo.finish_merge(None, None).unwrap_err();
        assert!(matches!(error, CoreError::Config(_)), "{error:?}");
        assert!(
            error.to_string().contains("unresolved merge conflict"),
            "{error}"
        );
        assert!(error.to_string().contains("a.txt"), "{error}");
        // Nothing was committed and the merge is still in progress.
        assert_eq!(repo.head().unwrap(), ours);
        assert!(repo.merge_state().unwrap().is_some());
    }

    #[test]
    fn finish_merge_after_resolving_conflicts_creates_a_two_parent_commit() {
        let dir = TestDir::new();
        let (repo, ours, theirs) = merge_conflict_setup(&dir);
        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Conflicts);

        write(&dir, "a.txt", "resolved\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        let merged = repo.finish_merge(None, None).unwrap();

        let commit = repo.read_commit(merged).unwrap();
        assert_eq!(commit.parents(), &[ours, theirs]);
        assert_eq!(commit.message(), "Merge feature");
        assert_eq!(repo.head().unwrap(), merged);
        assert!(repo.merge_state().unwrap().is_none());
        assert_eq!(
            fs::read_to_string(dir.0.join("a.txt")).unwrap(),
            "resolved\n"
        );
        assert!(repo.status().unwrap().staged.is_empty());
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn finish_merge_uses_the_given_message() {
        let dir = TestDir::new();
        let (repo, _ours, _theirs) = merge_conflict_setup(&dir);
        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Conflicts);

        write(&dir, "a.txt", "resolved\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        let merged = repo
            .finish_merge(Some("custom merge message"), None)
            .unwrap();
        assert_eq!(
            repo.read_commit(merged).unwrap().message(),
            "custom merge message"
        );
        assert!(repo.merge_state().unwrap().is_none());
    }

    #[test]
    fn tags_resolve_as_revisions() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        let _second = commit_files(&repo, "second");
        assert_eq!(repo.create_tag("v1", Some(&first.to_hex())).unwrap(), first);

        assert_eq!(repo.resolve_revision("v1").unwrap(), first);
        assert_eq!(repo.revision_tree_entries("v1").unwrap().len(), 1);
        // A tag name that does not exist still falls through to the hex rules.
        assert!(repo.resolve_revision("v2").is_err());
    }

    #[test]
    fn merge_refuses_a_dirty_worktree() {
        let dir = TestDir::new();
        let (repo, _base, _central, _feature) = merge_setup(&dir);
        write(&dir, "a.txt", "uncommitted\n");
        let error = repo.merge("feature", None, None).unwrap_err();
        assert!(format!("{error}").contains("working tree"));
    }

    #[test]
    fn merge_base_rejects_multiple_bases() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let identity = Identity::new("Test", "test@example.com", 1, 0);
        let tree = repo.read_commit(repo.head().unwrap()).unwrap().tree();
        let make = |parents: Vec<ObjectId>, message: &str| {
            let commit = Commit::new(
                parents,
                tree,
                identity.clone(),
                identity.clone(),
                message.to_owned(),
                repo.line_id(),
            )
            .unwrap();
            repo.store().write(&Object::Commit(commit)).unwrap()
        };
        let first = make(Vec::new(), "first");
        let second = make(Vec::new(), "second");
        let left = make(vec![first, second], "left");
        let right = make(vec![first, second], "right");
        let error = repo.merge_base(left, right).unwrap_err();
        assert!(format!("{error}").contains("multiple merge bases"));
    }

    #[test]
    fn reset_hard_moves_head_index_and_worktree() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "b\n");
        let v1 = commit_files(&repo, "v1");

        fs::remove_file(dir.0.join("b.txt")).unwrap();
        write(&dir, "a.txt", "two\n");
        write(&dir, "c.txt", "c\n");
        repo.add_paths(&[".".to_owned()]).unwrap();
        repo.add_all_tracked().unwrap();
        let v2 = repo.commit("v2").unwrap();

        write(&dir, "a.txt", "dirty\n");
        write(&dir, "untracked.txt", "keep\n");
        repo.reset_hard(&v1.to_string()).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "one\n");
        assert_eq!(fs::read_to_string(dir.0.join("b.txt")).unwrap(), "b\n");
        assert!(!dir.0.join("c.txt").exists());
        assert_eq!(
            fs::read_to_string(dir.0.join("untracked.txt")).unwrap(),
            "keep\n"
        );
        assert_eq!(repo.head().unwrap(), v1);
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty());
        assert!(status.unstaged.is_empty());
        assert_eq!(status.untracked, vec!["untracked.txt".to_owned()]);
        assert!(repo.fsck_all_lines().unwrap().ok());

        repo.reset_hard(&v2.to_string()).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "two\n");
        assert!(!dir.0.join("b.txt").exists());
        assert_eq!(fs::read_to_string(dir.0.join("c.txt")).unwrap(), "c\n");
        assert!(dir.0.join("untracked.txt").exists());
        assert_eq!(repo.head().unwrap(), v2);
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn reset_hard_refuses_during_a_merge() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "base\n");
        commit_files(&repo, "base");
        let meta = repo.add_line("feature", None).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        write(&dir, "a.txt", "feature\n");
        commit_files(&feature, "feature");
        repo.change_line("central", true).unwrap();
        write(&dir, "a.txt", "central\n");
        commit_files(&repo, "central");

        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Conflicts);
        let error = repo.reset_hard("HEAD").unwrap_err();
        assert!(format!("{error}").contains("merge in progress"));
        repo.merge_abort().unwrap();
    }

    #[test]
    fn view_apply_materializes_and_status_ignores_outside_paths() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "docs/a.txt", "a\n");
        write(&dir, "src/b.txt", "b\n");
        commit_files(&repo, "base");
        let head = repo.head().unwrap();
        let entries = repo.read_index().unwrap().entries().len();

        repo.save_view("docs", &["docs".to_owned()]).unwrap();
        repo.apply_view("docs").unwrap();
        assert_eq!(repo.head().unwrap(), head);
        assert_eq!(repo.read_index().unwrap().entries().len(), entries);

        // Simulate an unmaterialized out-of-view file.
        fs::remove_file(dir.0.join("src/b.txt")).unwrap();
        write(&dir, "top.txt", "outside\n");
        write(&dir, "docs/untracked.txt", "inside\n");
        let status = repo.status().unwrap();
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert_eq!(status.untracked, vec!["docs/untracked.txt".to_owned()]);
        assert!(status.staged.is_empty());

        // In-view deletions are still reported.
        fs::remove_file(dir.0.join("docs/a.txt")).unwrap();
        let status = repo.status().unwrap();
        assert!(status
            .unstaged
            .iter()
            .any(|entry| entry.path == "docs/a.txt"));

        // Applying the view materializes the missing in-view file only.
        let written = repo.apply_view("docs").unwrap();
        assert_eq!(written, 1);
        assert_eq!(fs::read_to_string(dir.0.join("docs/a.txt")).unwrap(), "a\n");
        assert!(!dir.0.join("src/b.txt").exists());
        assert_eq!(
            fs::read_to_string(dir.0.join("top.txt")).unwrap(),
            "outside\n"
        );
        assert!(repo.status().unwrap().unstaged.is_empty());

        // Clearing the view restores the full worktree without touching files.
        repo.clear_view().unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("src/b.txt")).unwrap(), "b\n");
        assert!(dir.0.join("top.txt").exists());
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn checkout_honors_the_active_view() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "docs/a.txt", "a\n");
        write(&dir, "src/b.txt", "b\n");
        commit_files(&repo, "base");
        repo.save_view("docs", &["docs".to_owned()]).unwrap();
        repo.apply_view("docs").unwrap();
        fs::remove_file(dir.0.join("src/b.txt")).unwrap();

        repo.checkout_force("HEAD").unwrap();
        assert!(!dir.0.join("src/b.txt").exists());
        assert!(dir.0.join("docs/a.txt").exists());
        assert_eq!(repo.read_index().unwrap().entries().len(), 2);
        assert!(repo.status().unwrap().unstaged.is_empty());
    }

    #[test]
    fn add_all_tracked_does_not_delete_out_of_view_entries() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "docs/a.txt", "a\n");
        write(&dir, "src/b.txt", "b\n");
        commit_files(&repo, "base");
        repo.save_view("docs", &["docs".to_owned()]).unwrap();
        repo.apply_view("docs").unwrap();
        fs::remove_file(dir.0.join("src/b.txt")).unwrap();

        repo.add_all_tracked().unwrap();
        let index = repo.read_index().unwrap();
        assert!(index
            .entries()
            .iter()
            .any(|entry| entry.path == "src/b.txt"));
        assert!(repo.status().unwrap().staged.is_empty());
    }

    #[test]
    fn pinned_object_survives_gc_until_removed() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let identity = Identity::new("Test", "test@example.com", 1, 0);
        let tree = repo.read_commit(repo.head().unwrap()).unwrap().tree();
        let orphan = Commit::new(
            Vec::new(),
            tree,
            identity.clone(),
            identity,
            "orphan".to_owned(),
            repo.line_id(),
        )
        .unwrap();
        let orphan_id = repo.store().write(&Object::Commit(orphan)).unwrap();

        repo.pin_add("keep", &orphan_id.to_hex()).unwrap();
        repo.gc(false).unwrap();
        assert!(repo.store().exists(orphan_id));
        assert!(repo.fsck_all_lines().unwrap().ok());

        repo.pin_remove("keep").unwrap();
        repo.gc(false).unwrap();
        assert!(!repo.store().exists(orphan_id));
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn a_missing_pinned_object_fails_gc_closed() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let head = repo.head().unwrap();
        repo.pin_add("head", &head.to_hex()).unwrap();
        fs::remove_file(repo.store().object_path(head)).unwrap();

        assert!(repo.gc(false).is_err());
        let check = repo.fsck_all_lines().unwrap();
        assert!(!check.ok());
    }

    #[test]
    fn remove_branchline_detaches_checkout_and_keeps_history() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let entry = repo.add_branchline("feature", None).unwrap();
        let branch_path = std::path::PathBuf::from(&entry.path);
        let branch = Repository::open_branchline(&branch_path).unwrap();
        fs::write(branch_path.join("branch.txt"), b"branch\n").unwrap();
        branch.stage_file("branch.txt").unwrap();
        branch.commit("branch work").unwrap();
        let branch_head = branch.head().unwrap();
        repo.change_line("central", true).unwrap();

        // Untracked files block a normal remove.
        fs::write(branch_path.join("scratch.txt"), b"scratch\n").unwrap();
        let error = repo.remove_branchline("feature", false).unwrap_err();
        assert!(format!("{error}").contains("uncommitted"));
        repo.remove_branchline("feature", true).unwrap();
        assert!(!branch_path.exists());
        assert!(repo.list_branchlines().unwrap().is_empty());

        // The line and its history are kept.
        let feature = repo.line_meta("feature").unwrap();
        let feature_id = LineId::from_hex(&feature.id).unwrap();
        assert_eq!(repo.line_head(feature_id).unwrap(), branch_head);
        assert!(repo.fsck_all_lines().unwrap().ok());

        // Removing the registry entry after the directory disappeared is safe.
        let mut registry = Branchlines::read(repo.metro_dir()).unwrap();
        registry.branches.insert(
            "feature2".to_owned(),
            BranchlineEntry {
                name: "feature2".to_owned(),
                line_id: feature.id.clone(),
                path: branch_path.display().to_string(),
            },
        );
        registry.write(repo.metro_dir()).unwrap();
        repo.remove_branchline("feature2", false).unwrap();
        assert!(repo.list_branchlines().unwrap().is_empty());
    }

    #[test]
    fn copied_repository_branchline_writes_to_the_copy() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let entry = repo.add_branchline("feat", None).unwrap();
        let feat_id = LineId::from_hex(&entry.line_id).unwrap();
        let before = repo.line_head(feat_id).unwrap();

        let copy = TestDir::new();
        copy_dir_all(&dir.0, &copy.0).unwrap();
        let copy_repo = Repository::open(&copy.0).unwrap();
        let copy_branch_dir = copy.0.join(".metro").join("branches").join("feat");
        let branch = Repository::open_branchline(&copy_branch_dir).unwrap();
        fs::write(copy_branch_dir.join("b.txt"), b"copy\n").unwrap();
        branch.add_paths(&["b.txt".to_owned()]).unwrap();
        let new_head = branch.commit("copy").unwrap();

        // The copy advances its own line; the original is untouched.
        assert_eq!(copy_repo.line_head(feat_id).unwrap(), new_head);
        assert_eq!(repo.line_head(feat_id).unwrap(), before);
        assert!(!dir.0.join(".metro/branches/feat/b.txt").exists());
        assert!(repo.fsck_all_lines().unwrap().ok());
        assert!(copy_repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn remove_branchline_ignores_a_stale_registry_path() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let outside = dir.0.join("outside");
        fs::create_dir_all(&outside).unwrap();
        fs::write(outside.join("keep.txt"), b"keep\n").unwrap();
        let mut registry = Branchlines::read(repo.metro_dir()).unwrap();
        registry.branches.insert(
            "evil".to_owned(),
            BranchlineEntry {
                name: "evil".to_owned(),
                line_id: repo.line_id().to_hex(),
                path: outside.display().to_string(),
            },
        );
        registry.write(repo.metro_dir()).unwrap();

        // The stored path is display-only; removal never follows it.
        repo.remove_branchline("evil", true).unwrap();
        assert!(outside.join("keep.txt").is_file());
        assert!(repo.list_branchlines().unwrap().is_empty());
    }

    #[test]
    fn remove_sideline_requires_a_valid_backup_and_can_be_forced() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let entry = repo.add_sideline("sub").unwrap();
        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        write(&dir, "sub/a.txt", "two\n");
        nested.stage_file("a.txt").unwrap();
        nested.commit("second").unwrap();

        // Simulate a sideline created before `add` wrote the central pack.
        fs::remove_dir_all(crate::sideline::pack_dir(repo.metro_dir(), &entry.id)).unwrap();
        let error = repo.remove_sideline("sub", false).unwrap_err();
        assert!(format!("{error}").contains("no central backup"));
        repo.pack_sideline("sub").unwrap();

        // The nested checkout moved after the pack: the backup is stale.
        write(&dir, "sub/a.txt", "three\n");
        nested.stage_file("a.txt").unwrap();
        nested.commit("third").unwrap();
        let error = repo.remove_sideline("sub", false).unwrap_err();
        assert!(format!("{error}").contains("stale"));
        repo.pack_sideline("sub").unwrap();

        // Dirty work needs --force, but the backup is still required.
        write(&dir, "sub/a.txt", "dirty\n");
        let error = repo.remove_sideline("sub", false).unwrap_err();
        assert!(format!("{error}").contains("uncommitted"));
        repo.remove_sideline("sub", true).unwrap();
        assert!(!dir.0.join("sub").exists());
        assert!(repo.list_sidelines().unwrap().is_empty());
        assert!(repo.status().unwrap().mounts.is_empty());
        assert!(repo.fsck_all_lines().unwrap().ok());
        assert!(
            crate::sideline::pack_meta_path(repo.metro_dir(), &entry.id).is_file(),
            "the central backup must be kept"
        );
    }

    #[test]
    fn remove_sideline_resumes_after_the_mount_was_removed() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "sub/a.txt", "one\n");
        commit_files(&repo, "first");
        repo.migrate_format().unwrap();
        let entry = repo.add_sideline("sub").unwrap();
        repo.pack_sideline("sub").unwrap();

        // Simulate a crash after the Mount-removal commit.
        repo.with_line_tx(|tx| {
            repo.commit_with_tx(
                tx,
                "sideline remove sub",
                &[],
                false,
                None,
                &["sub".to_owned()],
                false,
            )
        })
        .unwrap();
        let nested = Repository::open_named(dir.0.join("sub"), ".metro_sideline").unwrap();
        let head = nested.head().unwrap();

        repo.remove_sideline("sub", false).unwrap();
        assert!(!dir.0.join("sub").exists());
        assert!(repo.list_sidelines().unwrap().is_empty());
        let meta = crate::sideline::pack_meta_path(repo.metro_dir(), &entry.id);
        assert!(meta.is_file());
        let text = fs::read_to_string(meta).unwrap();
        assert!(text.contains(&head.to_hex()));
        assert!(repo.fsck_all_lines().unwrap().ok());
    }

    #[test]
    fn orphans_match_gc_candidates_and_follow_pins() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let orphan = repo
            .store()
            .write(&Object::Blob(Blob::new(b"orphan".to_vec())))
            .unwrap();

        let fsck_orphans: std::collections::BTreeSet<ObjectId> = repo
            .fsck_all_lines()
            .unwrap()
            .unreachable
            .into_iter()
            .collect();
        let gc_candidates: std::collections::BTreeSet<ObjectId> =
            repo.gc(true).unwrap().unreachable.into_iter().collect();
        assert_eq!(fsck_orphans, gc_candidates);
        assert_eq!(
            repo.orphans()
                .unwrap()
                .into_iter()
                .collect::<std::collections::BTreeSet<_>>(),
            fsck_orphans
        );
        assert!(fsck_orphans.contains(&orphan));

        repo.pin_add("keep", &orphan.to_hex()).unwrap();
        assert!(!repo.orphans().unwrap().contains(&orphan));
        assert!(repo.fsck_all_lines().unwrap().unreachable.is_empty());

        repo.pin_remove("keep").unwrap();
        assert!(repo.orphans().unwrap().contains(&orphan));

        // A dangling root is an error, not an orphan.
        let head = repo.head().unwrap();
        repo.pin_add("head", &head.to_hex()).unwrap();
        fs::remove_file(repo.store().object_path(head)).unwrap();
        assert!(repo.orphans().is_err());
    }

    #[test]
    fn max_path_bytes_limits_staging_and_index_reads() {
        let dir = TestDir::new();
        let _ = init(&dir);
        let config_path = dir.0.join(".metro").join("config.toml");
        let text = fs::read_to_string(&config_path)
            .unwrap()
            .replace("max_path_bytes = 32767", "max_path_bytes = 8");
        fs::write(&config_path, text).unwrap();
        let repo = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(repo.config().max_path_bytes, 8);

        write(&dir, "longname.txt", "x\n");
        assert!(matches!(
            repo.add_paths(&["longname.txt".to_owned()]),
            Err(CoreError::InvalidPath(_))
        ));

        let index = Index::new(
            repo.line_id(),
            ObjectId::ZERO,
            0,
            0,
            vec![IndexEntry::new(
                "longname.txt",
                FileMode::Regular,
                ObjectId::ZERO,
                1,
                0,
                0,
                [0; 24],
                0,
            )
            .unwrap()],
        )
        .unwrap();
        index.write(&repo.index_path()).unwrap();
        assert!(matches!(repo.read_index(), Err(CoreError::CorruptIndex(_))));
    }

    #[test]
    fn large_files_are_chunked_and_roundtrip() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let data: Vec<u8> = (0..2 * 1024 * 1024)
            .map(|index| (index * 31 % 251) as u8)
            .collect();
        fs::write(dir.0.join("big.bin"), &data).unwrap();
        repo.add_paths(&["big.bin".to_owned()]).unwrap();
        let entry = repo.read_index().unwrap().entries()[0].clone();
        assert!(entry.is_chunked());
        let commit_id = repo.commit("big").unwrap();
        let commit = repo.head_commit().unwrap().unwrap();
        let tree = match repo.store().read(commit.tree()).unwrap() {
            Object::Tree(tree) => tree,
            other => panic!("expected tree, got {other:?}"),
        };
        assert_eq!(tree.entries()[0].kind, TreeEntryKind::ChunkList);

        fs::remove_file(dir.0.join("big.bin")).unwrap();
        repo.checkout(&commit_id.to_string()).unwrap();
        assert_eq!(fs::read(dir.0.join("big.bin")).unwrap(), data);
        assert!(repo.status().unwrap().unstaged.is_empty());
        assert!(repo.fsck().unwrap().ok());

        repo.gc(false).unwrap();
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn parallel_add_stages_all_files() {
        let dir = TestDir::new();
        let repo = init(&dir).with_workers(4);
        for index in 0..200 {
            write(
                &dir,
                &format!("d{}/f{index}.txt", index % 10),
                &format!("{index}\n"),
            );
        }
        let count = repo.add_paths(&[".".to_owned()]).unwrap();
        assert_eq!(count, 200);
        assert_eq!(repo.read_index().unwrap().entries().len(), 200);
        repo.commit("parallel").unwrap();
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn init_writes_the_unborn_ref() {
        let dir = TestDir::new();
        let repo = init(&dir);
        assert!(repo.refs().path().is_file());
        assert_eq!(repo.ref_state().unwrap(), Ref::UNBORN);
    }

    #[test]
    fn missing_ref_is_reported_as_corruption() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        fs::remove_file(repo.refs().path()).unwrap();

        assert!(matches!(repo.head(), Err(CoreError::CorruptRef(_))));
        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report.errors.iter().any(|issue| issue.code == "ref"));
    }

    #[test]
    fn staging_replaces_prefix_conflicting_entries() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "node", "file\n");
        commit_files(&repo, "file");

        fs::remove_file(dir.0.join("node")).unwrap();
        write(&dir, "node/x", "x\n");
        let staged = repo.add_paths(&["node".to_owned()]).unwrap();
        assert_eq!(staged, 1);
        repo.commit("directory").unwrap();

        let entries = repo.head_tree_entries().unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].path, "node/x");
    }

    #[test]
    fn recover_rebuilds_a_corrupt_index() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");

        let mut bytes = fs::read(repo.index_path()).unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        fs::write(repo.index_path(), bytes).unwrap();
        assert!(repo.read_index().is_err());

        repo.recover().unwrap();
        let report = repo.fsck().unwrap();
        assert!(report.ok(), "errors: {:?}", report.errors);
    }

    #[test]
    fn recover_to_repairs_a_ref_pointing_at_a_missing_object() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "b.txt", "two\n");
        let second = commit_files(&repo, "second");

        // Simulate unsafe power loss: the ref points at an object that is gone.
        let ref_state = repo.ref_state().unwrap();
        repo.refs()
            .update(ref_state.generation, ObjectId::from_bytes([7; 32]).into())
            .unwrap();
        let error = repo.recover().unwrap_err();
        assert!(
            matches!(&error, CoreError::CorruptRef(message) if message.contains("recover --to")),
            "{error:?}"
        );

        let restored = repo.recover_to(&first.to_hex()).unwrap();
        assert_eq!(restored, first);
        assert_eq!(repo.head().unwrap(), first);
        let index = repo.read_index().unwrap();
        assert_eq!(index.head, first);
        assert!(!index.entries().iter().any(|entry| entry.path == "b.txt"));
        // The worktree is not rewritten; b.txt becomes untracked.
        let status = repo.status().unwrap();
        assert!(status.untracked.iter().any(|path| path == "b.txt"));
        assert!(repo.fsck().unwrap().ok());

        // A tree is not a valid recovery target.
        let tree = repo.read_commit(second).unwrap().tree();
        let error = repo.recover_to(&tree.to_hex()).unwrap_err();
        assert!(matches!(error, CoreError::InvalidRevision(_)), "{error:?}");
    }

    #[test]
    fn recover_to_keeps_staged_changes_and_leaves_the_worktree_alone() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "second");

        // Stage one modification and one addition on top of the second commit.
        write(&dir, "a.txt", "staged\n");
        repo.stage_file("a.txt").unwrap();
        write(&dir, "c.txt", "new\n");
        repo.stage_file("c.txt").unwrap();

        repo.recover_to(&first.to_hex()).unwrap();
        assert_eq!(repo.head().unwrap(), first);

        let status = repo.status().unwrap();
        let staged: Vec<(&str, ChangeKind)> = status
            .staged
            .iter()
            .map(|entry| (entry.path.as_str(), entry.kind))
            .collect();
        assert!(
            staged.contains(&("a.txt", ChangeKind::Modified)),
            "{staged:?}"
        );
        assert!(staged.contains(&("c.txt", ChangeKind::Added)), "{staged:?}");
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);

        // The worktree is untouched; b.txt from the discarded commit is now
        // untracked but still on disk.
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "staged\n");
        assert_eq!(fs::read_to_string(dir.0.join("c.txt")).unwrap(), "new\n");
        assert!(status.untracked.iter().any(|path| path == "b.txt"));
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn recover_to_repairs_a_truncated_ref_file() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");

        fs::write(repo.refs().path(), b"broken").unwrap();
        assert!(matches!(repo.head(), Err(CoreError::CorruptRef(_))));

        let restored = repo.recover_to(&first.to_hex()).unwrap();
        assert_eq!(restored, first);
        assert_eq!(repo.head().unwrap(), first);
        assert_eq!(repo.read_index().unwrap().head, first);
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty(), "{:?}", status.staged);
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn list_commit_summaries_returns_readable_commits() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "b.txt", "two\n");
        let second = commit_files(&repo, "second");

        let summaries = repo.list_commit_summaries(10).unwrap();
        assert_eq!(summaries.len(), 2);
        assert!(summaries.iter().any(|entry| entry.id == first));
        assert!(summaries.iter().any(|entry| entry.id == second));
        assert!(summaries.iter().any(|entry| entry.message == "first"));
        assert!(summaries.iter().any(|entry| entry.message == "second"));
        assert_eq!(repo.list_commit_summaries(1).unwrap().len(), 1);
    }

    #[test]
    fn prune_corrupt_objects_removes_only_unreachable_corrupt_loose_objects() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");

        let corrupt = ObjectId::from_bytes([9; 32]);
        let corrupt_path = repo.store().object_path(corrupt);
        fs::create_dir_all(corrupt_path.parent().unwrap()).unwrap();
        fs::write(&corrupt_path, b"").unwrap();
        let valid = repo
            .store()
            .write(&Object::Blob(Blob::new(b"orphan".to_vec())))
            .unwrap();
        let valid_path = repo.store().object_path(valid);

        let dry = repo.prune_corrupt_objects(true).unwrap();
        assert!(dry.dry_run);
        assert_eq!(dry.corrupt_unreachable, 1);
        assert_eq!(dry.removed, 0);
        assert!(corrupt_path.is_file());

        let report = repo.prune_corrupt_objects(false).unwrap();
        assert_eq!(report.corrupt_unreachable, 1);
        assert_eq!(report.removed, 1);
        assert!(report.kept_valid >= 1);
        assert!(!corrupt_path.exists());
        assert!(valid_path.is_file());
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn prune_corrupt_objects_refuses_when_a_reachable_object_is_corrupt() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let head = repo.read_commit(repo.head().unwrap()).unwrap();
        let entries = repo.tree_entries(head.tree()).unwrap();
        let blob = entries[0].blob_id;
        let path = repo.store().object_path(blob);
        fs::write(&path, b"").unwrap();

        let error = repo.prune_corrupt_objects(true).unwrap_err();
        assert!(
            matches!(&error, CoreError::Config(message) if message.contains("reachability is incomplete")),
            "{error:?}"
        );
        assert!(path.is_file());
    }

    #[test]
    fn stage_and_commit() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "hello.txt", "hello\n");
        let entry = repo.stage_file("hello.txt").unwrap();
        assert_eq!(entry.path, "hello.txt");

        let commit_id = repo.commit("first").unwrap();
        assert_eq!(repo.head().unwrap(), commit_id);
        let commit = repo.head_commit().unwrap().unwrap();
        assert_eq!(commit.message(), "first");
        assert_eq!(commit.parents().len(), 0);

        let tree = match repo.store().read(commit.tree()).unwrap() {
            Object::Tree(tree) => tree,
            other => panic!("expected tree, got {other:?}"),
        };
        assert_eq!(tree.entries().len(), 1);
        assert_eq!(tree.entries()[0].name, "hello.txt");
        assert_eq!(tree.entries()[0].kind, TreeEntryKind::Blob);
        let blob = match repo.store().read(tree.entries()[0].id).unwrap() {
            Object::Blob(blob) => blob,
            other => panic!("expected blob, got {other:?}"),
        };
        assert_eq!(blob.bytes(), b"hello\n");
        assert_eq!(repo.read_index().unwrap().head, commit_id);

        assert!(matches!(repo.commit("second"), Err(CoreError::NoChanges)));
    }

    #[test]
    fn commit_requires_a_non_empty_index() {
        let dir = TestDir::new();
        let repo = init(&dir);
        assert!(matches!(repo.commit("empty"), Err(CoreError::NoChanges)));
    }

    #[test]
    fn can_commit_an_empty_tree_after_deleting_everything() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        fs::remove_file(dir.0.join("a.txt")).unwrap();
        repo.add_all_tracked().unwrap();
        let second = repo.commit("delete all").unwrap();
        let commit = repo.head_commit().unwrap().unwrap();
        assert_eq!(repo.head().unwrap(), second);
        let tree = match repo.store().read(commit.tree()).unwrap() {
            Object::Tree(tree) => tree,
            other => panic!("expected tree, got {other:?}"),
        };
        assert!(tree.entries().is_empty());
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn checkout_handles_directory_to_file_transition() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "node/x", "inside\n");
        let first = commit_files(&repo, "directory");

        fs::remove_file(dir.0.join("node/x")).unwrap();
        fs::remove_dir(dir.0.join("node")).unwrap();
        write(&dir, "node", "file\n");
        repo.add_all_tracked().unwrap();
        repo.add_paths(&["node".to_owned()]).unwrap();
        repo.commit("file").unwrap();

        repo.checkout(&first.to_hex()).unwrap();
        assert_eq!(
            fs::read_to_string(dir.0.join("node/x")).unwrap(),
            "inside\n"
        );
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn checkout_force_discards_a_stale_index_after_external_push() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        let second = external_commit(&repo, first, &[("a.txt", "two\n")], "external");

        // The index still points at `first`; plain checkout refuses.
        assert!(matches!(
            repo.checkout("HEAD"),
            Err(CoreError::RebaseRequired(_))
        ));
        repo.checkout_force("HEAD").unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "two\n");
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty(), "{:?}", status.staged);
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
        assert!(status.untracked.is_empty(), "{:?}", status.untracked);
        assert_eq!(repo.read_index().unwrap().head, second);
    }

    #[test]
    fn checkout_handles_file_to_directory_transition() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "node", "file\n");
        let first = commit_files(&repo, "file");

        fs::remove_file(dir.0.join("node")).unwrap();
        write(&dir, "node/x", "inside\n");
        repo.add_all_tracked().unwrap();
        repo.add_paths(&["node".to_owned()]).unwrap();
        let second = repo.commit("directory").unwrap();

        // HEAD is the directory; check out the older file revision.
        repo.checkout(&first.to_hex()).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("node")).unwrap(), "file\n");
        assert_eq!(repo.head().unwrap(), second);
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn fsck_rejects_a_ref_pointing_at_a_blob() {
        let dir = TestDir::new();
        let repo = init(&dir);
        let blob = repo
            .store()
            .write(&Object::Blob(Blob::new(b"x".to_vec())))
            .unwrap();
        let reference = repo.ref_state().unwrap();
        assert!(reference.is_unborn());
        repo.refs()
            .write(
                Some(reference),
                Ref {
                    head: blob,
                    generation: reference.generation + 1,
                },
            )
            .unwrap();
        let report = repo.fsck().unwrap();
        assert!(!report.ok());
        assert!(report
            .errors
            .iter()
            .any(|issue| issue.code == "ref_not_commit"));
    }

    #[test]
    fn corrupt_index_next_is_discarded_by_recovery() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        fs::write(repo.index_next_path(), b"broken").unwrap();
        let report = repo.fsck().unwrap();
        assert!(report.errors.iter().any(|issue| issue.code == "index_next"));
        repo.recover().unwrap();
        assert!(!repo.index_next_path().exists());
        write(&dir, "a.txt", "two\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        repo.commit("second").unwrap();
    }

    #[test]
    fn rebuild_index_discards_a_pending_index_next() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let ref_state = repo.ref_state().unwrap();
        let mut next = repo.read_index().unwrap();
        next.head = ref_state.head;
        next.index_generation = ref_state.generation + 1;
        next.write(&repo.index_next_path()).unwrap();
        repo.rebuild_index_from_head().unwrap();
        assert!(!repo.index_next_path().exists());
        write(&dir, "b.txt", "b\n");
        repo.add_paths(&["b.txt".to_owned()]).unwrap();
        let index = repo.read_index().unwrap();
        assert!(!index.entries().iter().any(|entry| entry.path == "c.txt"));
    }

    #[cfg(unix)]
    #[test]
    fn status_reports_mode_only_changes() {
        use std::os::unix::fs::PermissionsExt;
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "run.sh", "echo\n");
        commit_files(&repo, "first");
        let path = dir.0.join("run.sh");
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o755);
        fs::set_permissions(&path, permissions).unwrap();
        let status = repo.status().unwrap();
        assert_eq!(status.unstaged.len(), 1);
        repo.add_paths(&["run.sh".to_owned()]).unwrap();
        let status = repo.status().unwrap();
        assert_eq!(status.staged.len(), 1);
        assert_eq!(status.staged[0].kind, ChangeKind::Modified);
        repo.commit("mode").unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn checkout_rejects_symlinked_parent() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "keep.txt", "keep\n");
        let first = commit_files(&repo, "first");

        let blob = repo
            .store()
            .write(&Object::Blob(Blob::new(b"x".to_vec())))
            .unwrap();
        let entries =
            vec![IndexEntry::new("dir/x", FileMode::Regular, blob, 1, 0, 0, [0; 24], 0).unwrap()];
        let tree = write_tree_from_index(&TestWriter(repo.store()), &entries).unwrap();
        let identity = Identity::new("Test", "test@example.com", 0, 0);
        let commit = Commit::new(
            vec![first],
            tree,
            identity.clone(),
            identity,
            "target",
            repo.line_id(),
        )
        .unwrap();
        let target = repo.store().write(&Object::Commit(commit)).unwrap();

        let outside = std::env::temp_dir().join(format!(
            "metro-outside-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir_all(&outside).unwrap();
        std::os::unix::fs::symlink(&outside, dir.0.join("dir")).unwrap();

        let result = repo.checkout(&target.to_hex());
        assert!(matches!(result, Err(CoreError::SymlinkUnsupported(_))));
        assert!(!outside.join("x").exists());
        assert!(dir.0.join("keep.txt").is_file());
        let _ = fs::remove_dir_all(outside);
    }

    #[cfg(windows)]
    #[test]
    fn add_case_variant_targets_the_existing_file() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        let count = repo.add_paths(&["A.txt".to_owned()]).unwrap();
        assert_eq!(count, 1);
        // The index keeps the on-disk spelling and never gains a duplicate.
        let index = repo.read_index().unwrap();
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].path, "a.txt");
    }

    #[cfg(windows)]
    #[test]
    fn checkout_validates_target_before_mutating_the_worktree() {
        use metro_domain::{Tree, TreeEntry};
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "keep.txt", "keep\n");
        let first = commit_files(&repo, "first");

        let a = repo
            .store()
            .write(&Object::Blob(Blob::new(b"A".to_vec())))
            .unwrap();
        let b = repo
            .store()
            .write(&Object::Blob(Blob::new(b"a".to_vec())))
            .unwrap();
        let upper = TreeEntry::new("A.txt", FileMode::Regular, TreeEntryKind::Blob, a).unwrap();
        let lower = TreeEntry::new("a.txt", FileMode::Regular, TreeEntryKind::Blob, b).unwrap();
        let tree = Tree::new(vec![upper, lower]).unwrap();
        let tree_id = repo.store().write(&Object::Tree(tree)).unwrap();
        let identity = Identity::new("Test", "test@example.com", 0, 0);
        let commit = Commit::new(
            vec![first],
            tree_id,
            identity.clone(),
            identity,
            "case collision",
            repo.line_id(),
        )
        .unwrap();
        let target = repo.store().write(&Object::Commit(commit)).unwrap();

        let result = repo.checkout(&target.to_hex());
        assert!(matches!(result, Err(CoreError::CorruptIndex(_))));
        assert_eq!(
            fs::read_to_string(dir.0.join("keep.txt")).unwrap(),
            "keep\n"
        );
        assert!(!dir.0.join("A.txt").exists());
        assert!(!dir.0.join("a.txt").exists());
    }

    #[test]
    fn add_directory_recursively() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "src/a.rs", "a");
        write(&dir, "src/nested/b.rs", "b");
        let count = repo.add_paths(&["src".to_owned()]).unwrap();
        assert_eq!(count, 2);
        let index = repo.read_index().unwrap();
        assert_eq!(index.entries().len(), 2);
        assert_eq!(index.entries()[0].path, "src/a.rs");
    }

    fn index_paths(repo: &Repository) -> Vec<String> {
        repo.read_index()
            .unwrap()
            .entries()
            .iter()
            .map(|entry| entry.path.clone())
            .collect()
    }

    fn ignore_fixture(dir: &TestDir) {
        write(dir, ".gitignore", "target/\n*.log\n!keep.log\n");
        write(dir, ".metroignore", "node_modules/\n");
        write(dir, "target/out.bin", "x");
        write(dir, "debug.log", "x");
        write(dir, "keep.log", "x");
        write(dir, "node_modules/pkg/index.js", "x");
        write(dir, "src/main.rs", "x");
        write(
            dir,
            ".git/config",
            "url = https://token@example.com/repo.git\n",
        );
    }

    #[test]
    fn add_respects_ignore_files_and_never_stages_dot_git() {
        let dir = TestDir::new();
        let repo = init(&dir);
        ignore_fixture(&dir);

        let count = repo.add_paths(&[".".to_owned()]).unwrap();
        assert_eq!(count, 3);
        assert_eq!(
            index_paths(&repo),
            vec![
                ".gitignore".to_owned(),
                "keep.log".to_owned(),
                "src/main.rs".to_owned(),
            ]
        );
    }

    #[test]
    fn add_force_includes_ignored_files_but_not_git_or_metro() {
        let dir = TestDir::new();
        let repo = init(&dir);
        ignore_fixture(&dir);

        let count = repo.add_paths_with_force(&[".".to_owned()], true).unwrap();
        assert_eq!(count, 6);
        let paths = index_paths(&repo);
        assert!(paths.contains(&"debug.log".to_owned()));
        assert!(paths.contains(&"target/out.bin".to_owned()));
        assert!(paths.contains(&"node_modules/pkg/index.js".to_owned()));
        assert!(!paths.iter().any(|path| path.starts_with(".git/")));
        assert!(!paths.iter().any(|path| path.starts_with(".metro/")));
    }

    #[test]
    fn add_rejects_explicit_ignored_path_without_force() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, ".gitignore", "*.log\n");
        write(&dir, "debug.log", "x");

        let error = repo.add_paths(&["debug.log".to_owned()]).unwrap_err();
        assert!(matches!(error, CoreError::IgnoredPath(path) if path == "debug.log"));
        assert_eq!(
            repo.add_paths_with_force(&["debug.log".to_owned()], true)
                .unwrap(),
            1
        );
    }

    #[test]
    fn tracked_files_stay_addable_after_they_become_ignored() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "debug.log", "one\n");
        repo.add_paths(&["debug.log".to_owned()]).unwrap();
        repo.commit("first").unwrap();

        write(&dir, ".gitignore", "*.log\n");
        write(&dir, "debug.log", "two\n");
        assert_eq!(repo.add_paths(&["debug.log".to_owned()]).unwrap(), 1);
        let status = repo.status().unwrap();
        assert!(status.staged.iter().any(|entry| entry.path == "debug.log"));
    }

    #[test]
    fn status_hides_ignored_untracked_files_but_keeps_tracked() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "tracked.txt", "one\n");
        write(&dir, "ignored.txt", "one\n");
        repo.add_paths(&["tracked.txt".to_owned()]).unwrap();
        repo.commit("first").unwrap();

        write(&dir, ".gitignore", "ignored.txt\n");
        repo.add_paths(&[".gitignore".to_owned()]).unwrap();
        let _ = repo.commit("ignore");
        write(&dir, "tracked.txt", "two\n");
        write(&dir, "ignored.txt", "two\n");

        let status = repo.status().unwrap();
        assert!(status.untracked.is_empty(), "{:?}", status.untracked);
        assert_eq!(
            status.unstaged,
            vec![StatusEntry {
                path: "tracked.txt".to_owned(),
                kind: ChangeKind::Modified,
            }]
        );
    }

    #[test]
    fn nested_ignore_files_apply_to_subdirectories() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, ".gitignore", "*.log\n");
        write(&dir, "sub/.gitignore", "*.tmp\n");
        write(&dir, "sub/a.tmp", "x");
        write(&dir, "sub/b.txt", "x");
        write(&dir, "sub/deep/c.tmp", "x");
        write(&dir, "sub/debug.log", "x");

        let count = repo.add_paths(&["sub".to_owned()]).unwrap();
        assert_eq!(count, 2);
        assert_eq!(
            index_paths(&repo),
            vec!["sub/.gitignore".to_owned(), "sub/b.txt".to_owned()]
        );
    }

    #[cfg(unix)]
    #[test]
    fn add_directory_skips_symlinks_and_reports_them() {
        use std::os::unix::fs::symlink;

        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "a");
        fs::create_dir_all(dir.0.join("sub")).unwrap();
        symlink("a.txt", dir.0.join("link.txt")).unwrap();
        symlink("../a.txt", dir.0.join("sub/link2.txt")).unwrap();

        let report = repo
            .add_paths_with_report(&[".".to_owned()], false)
            .unwrap();
        assert_eq!(report.staged, 1);
        assert_eq!(
            report.skipped_symlinks,
            vec!["link.txt".to_owned(), "sub/link2.txt".to_owned()]
        );
        assert_eq!(index_paths(&repo), vec!["a.txt".to_owned()]);
        let status = repo.status().unwrap();
        assert!(status.untracked.is_empty(), "{:?}", status.untracked);
    }

    #[cfg(windows)]
    #[test]
    fn case_only_rename_is_committable_on_windows() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "Case.txt", "hello\n");
        repo.add_paths(&["Case.txt".to_owned()]).unwrap();
        repo.commit("first").unwrap();

        fs::rename(dir.0.join("Case.txt"), dir.0.join("case.txt")).unwrap();
        let status = repo.status().unwrap();
        assert!(status.untracked.is_empty(), "{:?}", status.untracked);

        repo.add_all_tracked().unwrap();
        assert_eq!(index_paths(&repo), vec!["case.txt".to_owned()]);
        repo.commit("rename").unwrap();
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty(), "{:?}", status.staged);
        assert!(status.unstaged.is_empty(), "{:?}", status.unstaged);
    }

    #[cfg(windows)]
    #[test]
    fn explicit_add_adopts_the_on_disk_case() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "Case.txt", "hello\n");
        repo.add_paths(&["Case.txt".to_owned()]).unwrap();
        repo.commit("first").unwrap();

        fs::rename(dir.0.join("Case.txt"), dir.0.join("case.txt")).unwrap();
        repo.add_paths(&["case.txt".to_owned()]).unwrap();
        assert_eq!(index_paths(&repo), vec!["case.txt".to_owned()]);
        repo.commit("rename").unwrap();
    }

    #[test]
    fn status_reports_staged_unstaged_untracked() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "first");
        write(&dir, "a.txt", "ONE\n");
        write(&dir, "b.txt", "TWO\n");
        repo.stage_file("a.txt").unwrap();
        write(&dir, "c.txt", "new\n");

        let status = repo.status().unwrap();
        assert_eq!(
            status.staged,
            vec![StatusEntry {
                path: "a.txt".to_owned(),
                kind: ChangeKind::Modified
            }]
        );
        assert_eq!(
            status.unstaged,
            vec![StatusEntry {
                path: "b.txt".to_owned(),
                kind: ChangeKind::Modified
            }]
        );
        assert_eq!(status.untracked, vec!["c.txt".to_owned()]);
    }

    #[test]
    fn add_all_tracked_stages_deletions_only_for_tracked() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "a");
        write(&dir, "b.txt", "b");
        commit_files(&repo, "first");
        fs::remove_file(dir.0.join("a.txt")).unwrap();
        write(&dir, "untracked.txt", "u");

        repo.add_all_tracked().unwrap();
        let index = repo.read_index().unwrap();
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].path, "b.txt");
        assert!(!index.entries().iter().any(|e| e.path == "untracked.txt"));
    }

    #[test]
    fn checkout_restores_files_and_keeps_untracked() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        commit_files(&repo, "second");

        write(&dir, "keep.txt", "keep\n");
        repo.checkout(&first.to_hex()).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "one\n");
        assert_eq!(
            fs::read_to_string(dir.0.join("keep.txt")).unwrap(),
            "keep\n"
        );
    }

    #[test]
    fn checkout_refuses_dirty_tracked_file() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        commit_files(&repo, "second");
        write(&dir, "a.txt", "dirty\n");

        assert!(matches!(
            repo.checkout(&first.to_hex()),
            Err(CoreError::DirtyWorktree(_))
        ));
    }

    #[test]
    fn checkout_refuses_to_discard_staged_changes() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        write(&dir, "a.txt", "staged\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();

        assert!(matches!(
            repo.checkout("HEAD"),
            Err(CoreError::StagedChanges)
        ));
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "staged\n");
    }

    #[test]
    fn checkout_force_discards_staged_and_dirty_files() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        write(&dir, "a.txt", "staged\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();

        assert!(matches!(
            repo.checkout("HEAD"),
            Err(CoreError::StagedChanges)
        ));
        repo.checkout_force("HEAD").unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "one\n");
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn checkout_force_still_refuses_untracked_files() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        write(&dir, "b.txt", "untracked\n");

        let blob = repo
            .store()
            .write(&Object::Blob(Blob::new(b"target\n".to_vec())))
            .unwrap();
        let entries =
            vec![IndexEntry::new("b.txt", FileMode::Regular, blob, 1, 0, 0, [0; 24], 0).unwrap()];
        let tree = write_tree_from_index(&TestWriter(repo.store()), &entries).unwrap();
        let identity = Identity::new("Test", "test@example.com", 0, 0);
        let commit = Commit::new(
            Vec::new(),
            tree,
            identity.clone(),
            identity,
            "target",
            repo.line_id(),
        )
        .unwrap();
        let target = repo.store().write(&Object::Commit(commit)).unwrap();

        assert!(matches!(
            repo.checkout_force(&target.to_hex()),
            Err(CoreError::UntrackedConflict(_))
        ));
        assert_eq!(
            fs::read_to_string(dir.0.join("b.txt")).unwrap(),
            "untracked\n"
        );
    }

    #[test]
    fn checkout_force_can_return_from_an_older_revision() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        commit_files(&repo, "second");

        repo.checkout(&first.to_hex()).unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "one\n");
        assert!(matches!(
            repo.checkout("HEAD"),
            Err(CoreError::StagedChanges)
        ));
        repo.checkout_force("HEAD").unwrap();
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "two\n");
    }

    #[test]
    fn checkout_refuses_to_delete_dirty_file() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "keep\n");
        commit_files(&repo, "first");
        fs::remove_file(dir.0.join("a.txt")).unwrap();
        repo.add_all_tracked().unwrap();
        let second = repo.commit("second").unwrap();

        let first = repo.log(10).unwrap()[1].id;
        repo.checkout(&first.to_hex()).unwrap();
        assert!(dir.0.join("a.txt").is_file());
        write(&dir, "a.txt", "dirty\n");

        assert!(matches!(
            repo.checkout(&second.to_hex()),
            Err(CoreError::DirtyWorktree(_))
        ));
        assert!(dir.0.join("a.txt").is_file());
    }

    #[test]
    fn reset_soft_keeps_index_entries() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        commit_files(&repo, "second");

        repo.reset_soft(&first.to_hex()).unwrap();
        assert_eq!(repo.head().unwrap(), first);
        let index = repo.read_index().unwrap();
        assert_eq!(index.head, first);
        let status = repo.status().unwrap();
        assert_eq!(status.staged.len(), 1);
        assert_eq!(status.staged[0].kind, ChangeKind::Modified);
    }

    #[test]
    fn reset_mixed_rebuilds_index() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        commit_files(&repo, "second");

        repo.reset_mixed(&first.to_hex()).unwrap();
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty());
        assert_eq!(status.unstaged.len(), 1);
        assert_eq!(status.unstaged[0].kind, ChangeKind::Modified);
    }

    #[test]
    fn resolves_short_revisions() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        let hex = first.to_hex();
        assert_eq!(repo.resolve_revision(&hex[..12]).unwrap(), first);
        assert_eq!(repo.resolve_revision("HEAD").unwrap(), first);
        assert!(matches!(
            repo.resolve_revision(&hex[..4]),
            Err(CoreError::InvalidRevision(_))
        ));
    }

    #[test]
    fn log_walks_parents() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        let second = commit_files(&repo, "second");

        let entries = repo.log(10).unwrap();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, second);
        assert_eq!(entries[1].id, first);
    }

    #[test]
    fn resolves_parent_and_ancestor_suffixes() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        let second = commit_files(&repo, "second");
        write(&dir, "a.txt", "three\n");
        let third = commit_files(&repo, "third");

        assert_eq!(repo.resolve_revision("HEAD~1").unwrap(), second);
        assert_eq!(repo.resolve_revision("HEAD~2").unwrap(), first);
        assert_eq!(repo.resolve_revision("HEAD^").unwrap(), second);
        assert_eq!(repo.resolve_revision("HEAD^1").unwrap(), second);
        assert_eq!(repo.resolve_revision("HEAD~1^").unwrap(), first);
        assert_eq!(repo.resolve_revision("HEAD~0").unwrap(), third);
        assert_eq!(repo.resolve_revision("HEAD~").unwrap(), second);
        assert_eq!(
            repo.resolve_revision(&format!("{}~1", third.to_hex()))
                .unwrap(),
            second
        );
        assert_eq!(
            repo.resolve_revision(&format!("{}^", &third.to_hex()[..12]))
                .unwrap(),
            second
        );

        repo.create_tag("v2", Some(&second.to_hex())).unwrap();
        assert_eq!(repo.resolve_revision("v2~1").unwrap(), first);
        assert_eq!(repo.resolve_revision("v2^1").unwrap(), first);
    }

    #[test]
    fn resolves_second_parent_of_a_merge() {
        let dir = TestDir::new();
        let (repo, base, central_head, feature_head) = merge_setup(&dir);
        let report = repo.merge("feature", None, None).unwrap();
        let merge = report.commit.unwrap();

        assert_eq!(repo.resolve_revision("HEAD").unwrap(), merge);
        assert_eq!(repo.resolve_revision("HEAD^").unwrap(), central_head);
        assert_eq!(repo.resolve_revision("HEAD^1").unwrap(), central_head);
        assert_eq!(repo.resolve_revision("HEAD^2").unwrap(), feature_head);
        assert_eq!(repo.resolve_revision("HEAD~1").unwrap(), central_head);
        assert_eq!(repo.resolve_revision("HEAD~1~1").unwrap(), base);
        assert_eq!(repo.resolve_revision("HEAD^2~1").unwrap(), base);
    }

    #[test]
    fn revision_suffix_errors_name_the_input() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        commit_files(&repo, "second");

        for value in ["HEAD~9", "HEAD^2", "HEAD~2^2"] {
            match repo.resolve_revision(value) {
                Err(CoreError::RevisionNotFound(seen)) => assert_eq!(seen, value),
                other => panic!("{value}: {other:?}"),
            }
        }
        for value in [
            "",
            "~1",
            "^",
            "HEAD~x",
            "HEAD^x",
            "HEAD^0",
            "HEAD~1x",
            "HEAD^999999999999999999999999",
        ] {
            assert!(
                matches!(
                    repo.resolve_revision(value),
                    Err(CoreError::InvalidRevision(_))
                ),
                "{value}"
            );
        }
    }

    #[test]
    fn log_at_and_range_start_from_the_resolved_commit() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        let second = commit_files(&repo, "second");
        write(&dir, "a.txt", "three\n");
        let third = commit_files(&repo, "third");

        let at = repo.log_at("HEAD~1", 10).unwrap();
        assert_eq!(at.len(), 2);
        assert_eq!(at[0].id, second);
        assert_eq!(at[1].id, first);

        let range = repo
            .log_range(&first.to_hex(), &third.to_hex(), 10)
            .unwrap();
        assert_eq!(range.len(), 2);
        assert_eq!(range[0].id, third);
        assert_eq!(range[1].id, second);

        let limited = repo.log_range(&first.to_hex(), &third.to_hex(), 1).unwrap();
        assert_eq!(limited.len(), 1);
        assert_eq!(limited[0].id, third);
    }

    #[test]
    fn commit_amend_replaces_head_with_the_same_parents() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        let first = commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        let second = commit_files(&repo, "second");
        let before = repo.ref_state().unwrap();
        let old_tree = repo.read_commit(second).unwrap().tree();

        let amended = repo.commit_amend("second amended", None).unwrap();
        assert_ne!(amended, second);
        assert_eq!(repo.head().unwrap(), amended);

        let commit = repo.read_commit(amended).unwrap();
        assert_eq!(commit.parents(), &[first]);
        assert_eq!(commit.message(), "second amended");
        assert_eq!(commit.tree(), old_tree);
        assert_eq!(commit.line_id(), repo.line_id());

        let after = repo.ref_state().unwrap();
        assert_eq!(after.generation, before.generation + 1);
        let index = repo.read_index().unwrap();
        assert_eq!(index.head, amended);
        assert_eq!(index.index_generation, after.generation);
        assert_eq!(repo.log(10).unwrap().len(), 2);
    }

    #[test]
    fn commit_amend_commits_the_current_index() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        write(&dir, "a.txt", "two\n");
        let second = commit_files(&repo, "second");

        write(&dir, "b.txt", "new\n");
        repo.add_paths(&["b.txt".to_owned()]).unwrap();
        let amended = repo.commit_amend("second with b", None).unwrap();
        assert_ne!(amended, second);
        let entries = repo.tree_entries_at_commit(amended).unwrap();
        assert!(entries.iter().any(|entry| entry.path == "b.txt"));
        assert!(repo.status().unwrap().staged.is_empty());
    }

    #[test]
    fn commit_amend_refuses_an_unborn_head() {
        let dir = TestDir::new();
        let repo = init(&dir);
        assert!(matches!(
            repo.commit_amend("nothing", None),
            Err(CoreError::UnbornHead)
        ));
    }

    #[test]
    fn commit_amend_refuses_while_a_merge_is_in_progress() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");
        let meta = repo.add_line("feature", None).unwrap();
        let feature = Repository::open(dir.0.as_path())
            .unwrap()
            .select_line(LineId::from_hex(&meta.id).unwrap())
            .unwrap();
        write(&dir, "a.txt", "feature\n");
        commit_files(&feature, "feature");
        repo.change_line("central", true).unwrap();
        write(&dir, "a.txt", "central\n");
        repo.add_paths(&["a.txt".to_owned()]).unwrap();
        repo.commit("central").unwrap();

        let report = repo.merge("feature", None, None).unwrap();
        assert_eq!(report.outcome, MergeOutcome::Conflicts);
        assert!(repo.merge_state().unwrap().is_some());

        match repo.commit_amend("amended", None) {
            Err(CoreError::Config(message)) => {
                assert!(message.contains("merge in progress"), "{message}")
            }
            other => panic!("{other:?}"),
        }
        assert!(repo.merge_state().unwrap().is_some());
    }

    #[test]
    fn rebuilds_index_from_tree() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "hello.txt", "hello\n");
        repo.stage_file("hello.txt").unwrap();
        let commit_id = repo.commit("first").unwrap();
        fs::remove_file(repo.index_path()).unwrap();
        let rebuilt = repo.read_index().unwrap();
        assert_eq!(rebuilt.head, ObjectId::ZERO);
        repo.recover().unwrap();
        let rebuilt = repo.read_index().unwrap();
        assert_eq!(rebuilt.head, commit_id);
        assert_eq!(rebuilt.entries().len(), 1);
        assert_eq!(rebuilt.entries()[0].path, "hello.txt");
    }

    #[test]
    fn applies_matching_index_next() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "hello.txt", "hello\n");
        repo.stage_file("hello.txt").unwrap();
        repo.commit("first").unwrap();

        let ref_state = repo.ref_state().unwrap();
        let mut index = repo.read_index().unwrap();
        index.head = ref_state.head;
        index.index_generation = ref_state.generation + 1;
        index.written_at_ns = now_ns();
        index.write(&repo.index_next_path()).unwrap();
        repo.refs()
            .write(
                Some(ref_state),
                Ref {
                    head: ref_state.head,
                    generation: ref_state.generation + 1,
                },
            )
            .unwrap();

        repo.recover().unwrap();
        let index = repo.read_index().unwrap();
        assert_eq!(index.index_generation, ref_state.generation + 1);
        assert!(!repo.index_next_path().exists());
    }

    #[test]
    fn discards_index_next_when_ref_not_updated() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "hello.txt", "hello\n");
        repo.stage_file("hello.txt").unwrap();
        repo.commit("first").unwrap();

        let ref_state = repo.ref_state().unwrap();
        let mut index = repo.read_index().unwrap();
        index.index_generation = ref_state.generation + 1;
        index.written_at_ns = now_ns();
        index.write(&repo.index_next_path()).unwrap();

        repo.recover().unwrap();
        assert!(!repo.index_next_path().exists());
        assert_eq!(
            repo.read_index().unwrap().index_generation,
            ref_state.generation
        );
    }

    #[test]
    fn consistent_state_rejects_a_split_index_and_ref() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");

        let ref_state = repo.ref_state().unwrap();
        let mut index = repo.read_index().unwrap();
        index.head = ObjectId::from_bytes([9; 32]);
        index.index_generation = ref_state.generation + 1;
        index.write(&repo.index_path()).unwrap();

        let error = repo.consistent_state().unwrap_err();
        assert!(matches!(error, CoreError::Config(_)), "{error:?}");

        repo.rebuild_index_from_head().unwrap();
        let (snapshot_ref, snapshot_index) = repo.consistent_state().unwrap();
        assert_eq!(snapshot_ref.head, snapshot_index.head);
        assert_eq!(snapshot_index.index_generation, snapshot_ref.generation);
    }

    #[test]
    fn migrate_index_backs_up_v1_and_rebuilds() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("base").unwrap();
        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();

        // Downgrade the on-disk index to v1 (v2 adds a byte at offset 76).
        let path = repo.index_path();
        let v2 = fs::read(&path).unwrap();
        let mut v1 = v2.clone();
        v1.remove(76);
        v1[8..12].copy_from_slice(&1u32.to_le_bytes());
        let payload = v1.len() - 32;
        let checksum = metro_format::object_id(&v1[..payload]);
        v1[payload..].copy_from_slice(checksum.as_bytes());
        fs::write(&path, &v1).unwrap();

        let report = repo.migrate_index(false).unwrap();
        assert!(report.backed_up);
        assert!(report.base_assumed);
        assert!(path.with_extension("v1.bak").is_file());
        // The explicit rebuild uses HEAD, so staged changes are discarded.
        let index = repo.read_index().unwrap();
        assert!(!index.base_assumed);
        assert!(!index.entries().iter().any(|entry| entry.path == "b.txt"));
    }

    #[test]
    fn migrate_index_requires_force_for_a_corrupt_index() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("base").unwrap();

        fs::write(repo.index_path(), b"garbage").unwrap();
        let error = repo.migrate_index(false).unwrap_err();
        assert!(matches!(error, CoreError::RecoveryRequired(_)), "{error:?}");

        let report = repo.migrate_index(true).unwrap();
        assert!(report.backed_up);
        assert_eq!(report.entries, 1);
        assert!(!repo.read_index().unwrap().base_assumed);
    }

    #[test]
    fn chunk_threshold_is_configurable() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        assert_eq!(
            repo.chunk_threshold_bytes(),
            metro_domain::CHUNK_THRESHOLD_BYTES
        );
        repo.set_chunk_threshold_bytes(1024).unwrap();
        assert!(repo.set_chunk_threshold_bytes(0).is_err());

        // The setting is persisted in config.toml.
        let repo = Repository::open(dir.0.as_path()).unwrap();
        assert_eq!(repo.chunk_threshold_bytes(), 1024);

        let big = "x".repeat(2048);
        let small = "y".repeat(512);
        write(&dir, "big.txt", &big);
        write(&dir, "small.txt", &small);
        repo.stage_file("big.txt").unwrap();
        repo.stage_file("small.txt").unwrap();

        let index = repo.read_index().unwrap();
        let big = index
            .entries()
            .iter()
            .find(|entry| entry.path == "big.txt")
            .unwrap();
        let small = index
            .entries()
            .iter()
            .find(|entry| entry.path == "small.txt")
            .unwrap();
        assert!(big.is_chunked(), "2048 >= 1024 must be chunked");
        assert!(!small.is_chunked(), "512 < 1024 must stay a blob");
    }

    #[test]
    fn migrate_format_does_not_rewrite_objects() {
        let dir = TestDir::new();
        let mut repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "base");
        assert_eq!(repo.format_version(), 1);

        let ids = repo.store().list_object_ids().unwrap();
        assert!(!ids.is_empty());
        let before: Vec<(ObjectId, Vec<u8>)> = ids
            .iter()
            .map(|id| (*id, fs::read(repo.store().object_path(*id)).unwrap()))
            .collect();

        assert_eq!(repo.migrate_format().unwrap(), 2);
        assert_eq!(repo.format_version(), 2);
        assert_eq!(repo.store().list_object_ids().unwrap(), ids);
        for (id, bytes) in before {
            assert_eq!(fs::read(repo.store().object_path(id)).unwrap(), bytes);
        }
        // Old v1 trees/commits are still readable and fsck stays clean.
        assert!(repo.fsck().unwrap().ok());
        let head = repo.head().unwrap();
        assert!(repo.tree_entries_at_commit(head).unwrap().len() == 2);
    }

    #[test]
    fn status_reports_a_base_mismatch() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");

        let ref_state = repo.ref_state().unwrap();
        let mut index = repo.read_index().unwrap();
        index.head = ObjectId::from_bytes([9; 32]);
        index.index_generation = ref_state.generation + 1;
        index.write(&repo.index_path()).unwrap();

        let status = repo.status().unwrap();
        assert!(status.base_mismatch);
        assert_eq!(status.head, ref_state.head);
        assert_eq!(status.base_head, ObjectId::from_bytes([9; 32]));

        repo.rebuild_index_from_head().unwrap();
        assert!(!repo.status().unwrap().base_mismatch);
    }

    #[test]
    fn typed_reads_validate_object_kinds() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "base");

        let head = repo.head().unwrap();
        let commit = repo.read_commit_id(head.into()).unwrap();
        assert_eq!(commit.tree_id().as_object(), commit.tree());
        let entries = repo.tree_entries_typed(commit.tree_id()).unwrap();
        let entry = entries.iter().find(|entry| entry.path == "a.txt").unwrap();
        let blob = entry.blob().unwrap();
        assert_eq!(repo.read_blob_id(blob).unwrap(), b"one\n");
        assert!(entry.chunk_list().is_none());

        // A commit id is not a blob.
        assert!(repo.read_blob_id(head.into()).is_err());
    }

    #[test]
    fn external_head_move_requires_rebase_and_preserves_staged_changes() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("first").unwrap();

        // Stage a second file against the current head.
        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();
        let staged = repo.read_index().unwrap();
        let base = repo.ref_state().unwrap();
        assert_eq!(staged.head, base.head);
        assert!(staged.entries().iter().any(|entry| entry.path == "b.txt"));

        // Simulate another process pushing a commit: same tree, new commit
        // object, ref moves forward. The local index still points at `base`.
        let head = repo.read_commit(base.head).unwrap();
        let identity = Identity::new("Other", "other@example.com", 0, 0);
        let external = Commit::new(
            vec![base.head],
            head.tree(),
            identity.clone(),
            identity,
            "external\n",
            repo.line_id(),
        )
        .unwrap();
        let external_id = repo
            .vrw
            .transaction(Scope::Repo, Actor::Core, |tx| {
                tx.write_object(&Object::Commit(external))
            })
            .unwrap();
        repo.refs()
            .update(base.generation, external_id.into())
            .unwrap();

        // Committing would silently revert the external commit, so it stops.
        let error = repo.commit("second").unwrap_err();
        assert!(matches!(error, CoreError::RebaseRequired(_)), "{error:?}");

        // The staged entry and its base are preserved (M-17 / M-27).
        let after = repo.read_index().unwrap();
        assert_eq!(after.head, base.head);
        assert!(after.entries().iter().any(|entry| entry.path == "b.txt"));

        // `fsck --rebuild-index` is the explicit escape hatch.
        repo.rebuild_index_from_head().unwrap();
        let rebuilt = repo.read_index().unwrap();
        assert_eq!(rebuilt.head, external_id);
        assert!(!rebuilt.entries().iter().any(|entry| entry.path == "b.txt"));
    }

    #[test]
    fn index_rebase_carries_staged_changes_onto_an_external_head() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "local.txt", "base\n");
        commit_files(&repo, "first");
        let old_head = repo.head().unwrap();

        write(&dir, "local.txt", "local\n");
        repo.stage_file("local.txt").unwrap();

        let external = external_commit(
            &repo,
            old_head,
            &[("a.txt", "remote\n"), ("remote.txt", "new\n")],
            "external\n",
        );
        assert_eq!(repo.head().unwrap(), external);

        let report = repo.rebase_index(IndexRebaseOptions::default()).unwrap();
        assert_eq!(report.base, old_head);
        assert_eq!(report.head, external);
        assert_eq!(report.staged, 1);
        assert!(report.conflicts.is_empty());
        assert!(!report.discarded);

        let index = repo.read_index().unwrap();
        assert_eq!(index.head, external);
        assert_eq!(index.index_generation, repo.ref_state().unwrap().generation);
        assert!(!index.base_assumed);
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "remote\n");
        assert_eq!(
            fs::read_to_string(dir.0.join("remote.txt")).unwrap(),
            "new\n"
        );
        assert_eq!(
            fs::read_to_string(dir.0.join("local.txt")).unwrap(),
            "local\n"
        );

        let status = repo.status().unwrap();
        assert!(!status.base_mismatch);
        assert_eq!(status.staged.len(), 1);
        assert_eq!(status.staged[0].path, "local.txt");
        assert!(status.unstaged.is_empty());

        let second = repo.commit("second").unwrap();
        let files = repo.tree_entries_at_commit(second).unwrap();
        let a = files.iter().find(|entry| entry.path == "a.txt").unwrap();
        assert_eq!(repo.blob_bytes(a.blob_id).unwrap(), b"remote\n");
        let local = files
            .iter()
            .find(|entry| entry.path == "local.txt")
            .unwrap();
        assert_eq!(repo.blob_bytes(local.blob_id).unwrap(), b"local\n");
        assert!(files.iter().any(|entry| entry.path == "remote.txt"));
    }

    #[test]
    fn index_rebase_reports_conflicts_and_ours_keeps_the_staged_side() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let old_head = repo.head().unwrap();

        write(&dir, "a.txt", "local\n");
        repo.stage_file("a.txt").unwrap();
        let external = external_commit(&repo, old_head, &[("a.txt", "remote\n")], "external\n");

        let error = repo
            .rebase_index(IndexRebaseOptions::default())
            .unwrap_err();
        match error {
            CoreError::IndexRebaseConflict(paths) => assert_eq!(paths, vec!["a.txt".to_owned()]),
            other => panic!("unexpected error: {other:?}"),
        }
        // Nothing was written.
        assert_eq!(repo.read_index().unwrap().head, old_head);
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "local\n");

        let report = repo
            .rebase_index(IndexRebaseOptions {
                strategy: IndexRebaseStrategy::Ours,
                ..IndexRebaseOptions::default()
            })
            .unwrap();
        assert_eq!(report.conflicts, vec!["a.txt".to_owned()]);
        assert_eq!(report.resolution, Some(IndexRebaseStrategy::Ours));
        assert_eq!(repo.read_index().unwrap().head, external);
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "local\n");
        repo.commit("second").unwrap();
        let head = repo.head_tree_entries().unwrap();
        let a = head.iter().find(|entry| entry.path == "a.txt").unwrap();
        assert_eq!(repo.blob_bytes(a.blob_id).unwrap(), b"local\n");
    }

    #[test]
    fn index_rebase_theirs_takes_the_external_side() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let old_head = repo.head().unwrap();

        write(&dir, "a.txt", "local\n");
        repo.stage_file("a.txt").unwrap();
        let external = external_commit(&repo, old_head, &[("a.txt", "remote\n")], "external\n");

        let report = repo
            .rebase_index(IndexRebaseOptions {
                strategy: IndexRebaseStrategy::Theirs,
                ..IndexRebaseOptions::default()
            })
            .unwrap();
        assert_eq!(report.conflicts, vec!["a.txt".to_owned()]);
        assert_eq!(report.resolution, Some(IndexRebaseStrategy::Theirs));
        assert_eq!(report.head, external);
        assert_eq!(report.staged, 0);
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "remote\n");
        let index = repo.read_index().unwrap();
        let a = index
            .entries()
            .iter()
            .find(|entry| entry.path == "a.txt")
            .unwrap();
        assert_eq!(repo.blob_bytes(a.blob_id).unwrap(), b"remote\n");
    }

    #[test]
    fn index_rebase_refuses_to_overwrite_unstaged_edits() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let old_head = repo.head().unwrap();

        let external = external_commit(
            &repo,
            old_head,
            &[("a.txt", "remote\n"), ("remote.txt", "new\n")],
            "external\n",
        );
        write(&dir, "a.txt", "dirty\n");

        let error = repo
            .rebase_index(IndexRebaseOptions::default())
            .unwrap_err();
        assert!(matches!(error, CoreError::DirtyWorktree(path) if path == "a.txt"));
        assert_eq!(repo.head().unwrap(), external);
        assert_eq!(repo.read_index().unwrap().head, old_head);
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "dirty\n");
        // Preflight runs before any write, so the new path was not created.
        assert!(!dir.0.join("remote.txt").exists());
    }

    #[test]
    fn index_rebase_requires_from_for_an_assumed_base() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");
        let old_head = repo.head().unwrap();

        let external = external_commit(&repo, old_head, &[("a.txt", "remote\n")], "external\n");
        let mut index = repo.read_index().unwrap();
        index.base_assumed = true;
        index.write(&repo.index_path()).unwrap();

        let error = repo
            .rebase_index(IndexRebaseOptions::default())
            .unwrap_err();
        assert!(matches!(error, CoreError::RecoveryRequired(_)), "{error:?}");

        let report = repo
            .rebase_index(IndexRebaseOptions {
                from: Some(old_head.to_hex()),
                ..IndexRebaseOptions::default()
            })
            .unwrap();
        assert_eq!(report.head, external);
        assert!(!repo.read_index().unwrap().base_assumed);
        assert_eq!(fs::read_to_string(dir.0.join("a.txt")).unwrap(), "remote\n");
    }

    #[test]
    fn commit_refuses_an_assumed_base_until_rebase_proves_it() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");

        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();
        let mut index = repo.read_index().unwrap();
        index.base_assumed = true;
        index.write(&repo.index_path()).unwrap();

        // Even though the recorded head still matches the ref, the base
        // cannot be proven, so the commit is refused with guidance.
        let error = repo.commit("second").unwrap_err();
        assert!(matches!(error, CoreError::RebaseRequired(_)), "{error:?}");
        let text = error.to_string();
        assert!(text.contains("metro index rebase --from <rev>"), "{text}");
        assert!(text.contains("metro index migrate"), "{text}");

        // The staged entries are preserved for the rebase.
        let preserved = repo.read_index().unwrap();
        assert!(preserved.base_assumed);
        assert!(preserved
            .entries()
            .iter()
            .any(|entry| entry.path == "b.txt"));

        let head = repo.head().unwrap();
        let report = repo
            .rebase_index(IndexRebaseOptions {
                from: Some(head.to_hex()),
                ..IndexRebaseOptions::default()
            })
            .unwrap();
        assert_eq!(report.head, head);
        assert!(!repo.read_index().unwrap().base_assumed);

        let second = repo.commit("second").unwrap();
        let files = repo.tree_entries_at_commit(second).unwrap();
        assert!(files.iter().any(|entry| entry.path == "b.txt"));
        assert!(repo.fsck().unwrap().ok());
    }

    #[test]
    fn commit_refuses_an_assumed_base_until_migrate_rebuilds_it() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        commit_files(&repo, "first");

        write(&dir, "b.txt", "two\n");
        repo.stage_file("b.txt").unwrap();
        let mut index = repo.read_index().unwrap();
        index.base_assumed = true;
        index.write(&repo.index_path()).unwrap();

        let error = repo.commit("second").unwrap_err();
        assert!(matches!(error, CoreError::RebaseRequired(_)), "{error:?}");
        assert!(error.to_string().contains("metro index migrate"), "{error}");

        // Migration rebuilds from HEAD (staged changes are discarded), then
        // the file can be staged and committed normally.
        repo.migrate_index(false).unwrap();
        assert!(!repo.read_index().unwrap().base_assumed);
        repo.stage_file("b.txt").unwrap();
        let second = repo.commit("second").unwrap();
        let files = repo.tree_entries_at_commit(second).unwrap();
        assert!(files.iter().any(|entry| entry.path == "b.txt"));
    }

    #[test]
    fn index_rebase_discard_staged_rebuilds_from_head_and_keeps_the_worktree() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "local.txt", "base\n");
        commit_files(&repo, "first");
        let old_head = repo.head().unwrap();

        write(&dir, "local.txt", "local\n");
        repo.stage_file("local.txt").unwrap();
        external_commit(&repo, old_head, &[("a.txt", "remote\n")], "external\n");

        let report = repo
            .rebase_index(IndexRebaseOptions {
                discard_staged: true,
                ..IndexRebaseOptions::default()
            })
            .unwrap();
        assert!(report.discarded);
        assert_eq!(repo.read_index().unwrap().head, repo.head().unwrap());
        assert_eq!(
            fs::read_to_string(dir.0.join("local.txt")).unwrap(),
            "local\n"
        );
        let status = repo.status().unwrap();
        assert!(status.staged.is_empty());
        assert!(status
            .unstaged
            .iter()
            .any(|entry| entry.path == "local.txt"));
    }

    #[test]
    fn index_rebase_carries_a_staged_deletion() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        write(&dir, "b.txt", "two\n");
        commit_files(&repo, "first");
        let old_head = repo.head().unwrap();

        fs::remove_file(dir.0.join("b.txt")).unwrap();
        repo.add_all_tracked().unwrap();
        external_commit(&repo, old_head, &[("a.txt", "remote\n")], "external\n");

        let report = repo.rebase_index(IndexRebaseOptions::default()).unwrap();
        assert_eq!(report.staged, 1);
        assert!(!dir.0.join("b.txt").exists());
        let status = repo.status().unwrap();
        assert!(status
            .staged
            .iter()
            .any(|entry| entry.path == "b.txt" && entry.kind == ChangeKind::Deleted));
        assert!(status.unstaged.is_empty());
        let second = repo.commit("second").unwrap();
        let files = repo.tree_entries_at_commit(second).unwrap();
        assert!(!files.iter().any(|entry| entry.path == "b.txt"));
    }

    #[test]
    fn gc_is_refused_while_an_addon_session_runs() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("first").unwrap();

        let session = crate::addon_session::ActiveSession::begin(
            repo.metro_dir(),
            "demo",
            "1.0.0",
            repo.line_id(),
            repo.head().unwrap(),
        )
        .unwrap();
        let marker = session.marker_path().to_path_buf();
        assert!(marker.is_file());

        let error = repo.gc(false).unwrap_err();
        assert!(
            matches!(error, CoreError::Config(ref message) if message.contains("addon session")),
            "{error:?}"
        );
        assert!(marker.is_file());

        drop(session);
        assert!(!marker.exists());
        repo.gc(false).unwrap();
    }

    #[test]
    fn gc_prunes_a_stale_session_marker_and_keeps_its_head() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        repo.stage_file("a.txt").unwrap();
        let head = repo.commit("first").unwrap();

        // Simulate a crashed session: a valid marker with no live lease.
        let active = repo.metro_dir().join(crate::addon_session::ACTIVE_DIR);
        fs::create_dir_all(&active).unwrap();
        let marker = active.join("stale.toml");
        fs::write(
            &marker,
            format!(
                "session = \"stale\"\nname = \"demo\"\nversion = \"1.0.0\"\nline = \"{}\"\nhead = \"{}\"\nstarted_ns = 0\npid = 1\n",
                repo.line_id().to_hex(),
                head.to_hex()
            ),
        )
        .unwrap();

        repo.gc(false).unwrap();
        assert!(!marker.exists());
        assert!(repo.store().exists(head));
    }

    #[test]
    fn gc_fails_closed_on_an_unreadable_session_marker() {
        let dir = TestDir::new();
        let repo = init(&dir);
        write(&dir, "a.txt", "one\n");
        repo.stage_file("a.txt").unwrap();
        repo.commit("first").unwrap();

        let active = repo.metro_dir().join(crate::addon_session::ACTIVE_DIR);
        fs::create_dir_all(&active).unwrap();
        fs::write(active.join("broken.toml"), "not = [valid").unwrap();

        let error = repo.gc(false).unwrap_err();
        assert!(
            matches!(error, CoreError::Config(ref message) if message.contains("addon session marker")),
            "{error:?}"
        );
    }
}
