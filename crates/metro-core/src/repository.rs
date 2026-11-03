use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use metro_domain::{Blob, Commit, FileMode, Identity, LineId, Object, ObjectId};
use metro_format::object_id;
#[cfg(feature = "fault")]
use metro_storage::fault::{self, FaultPoint};
use metro_storage::{atomic_replace, atomic_write, ObjectStore, WriterLock};

use crate::config::RepoConfig;
use crate::error::CoreError;
use crate::index::{validate_index_path, Index, IndexEntry};
use crate::recovery::{self, IndexRecovery, IndexState, RefState};
use crate::refs::{Ref, RefStore};
use crate::tree::{flatten_tree, write_tree_from_index};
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
}

#[derive(Clone, Debug)]
pub struct LogEntry {
    pub id: ObjectId,
    pub commit: Commit,
}

#[derive(Debug)]
pub struct Repository {
    root: PathBuf,
    metro_dir: PathBuf,
    config: RepoConfig,
    store: ObjectStore,
    refs: RefStore,
    line_id: LineId,
    lock_timeout: Duration,
}

impl Repository {
    pub fn init(
        root: impl AsRef<Path>,
        user_name: impl Into<String>,
        user_email: impl Into<String>,
    ) -> Result<Self, CoreError> {
        let root = root.as_ref().to_path_buf();
        let metro_dir = root.join(".metro");
        let config_path = metro_dir.join("config.toml");
        if config_path.is_file() {
            return Err(CoreError::AlreadyInitialized);
        }

        let line_id = generate_line_id();
        let config = RepoConfig::new(line_id, user_name, user_email);
        let lock = WriterLock::acquire(&metro_dir)?;

        fs::create_dir_all(metro_dir.join("objects").join("tmp"))?;
        fs::create_dir_all(metro_dir.join("locks"))?;
        fs::create_dir_all(metro_dir.join("refs").join("lines"))?;
        fs::create_dir_all(metro_dir.join("audit"))?;
        fs::create_dir_all(metro_dir.join("tmp"))?;
        let line_dir = metro_dir.join("lines").join(line_id.to_hex());
        fs::create_dir_all(&line_dir)?;
        Index::empty(line_id).write(&line_dir.join("index"))?;
        config.save(&config_path)?;
        drop(lock);

        Self::open(&root)
    }

    pub fn open(root: impl AsRef<Path>) -> Result<Self, CoreError> {
        let root = root.as_ref().to_path_buf();
        let metro_dir = root.join(".metro");
        let config_path = metro_dir.join("config.toml");
        if !config_path.is_file() {
            return Err(CoreError::NotInitialized);
        }
        let config = RepoConfig::load(&config_path)?;
        let line_id = config.line_id()?;
        let store = ObjectStore::new(&metro_dir, config.max_object_size);
        let refs = RefStore::new(&metro_dir, line_id);
        Ok(Self {
            root,
            metro_dir,
            config,
            store,
            refs,
            line_id,
            lock_timeout: Duration::ZERO,
        })
    }

    /// Set how long write commands wait for the writer lock.
    pub fn with_lock_timeout(mut self, timeout: Duration) -> Self {
        self.lock_timeout = timeout;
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

    pub fn store(&self) -> &ObjectStore {
        &self.store
    }

    pub fn refs(&self) -> &RefStore {
        &self.refs
    }

    pub fn line_id(&self) -> LineId {
        self.line_id
    }

    pub fn index_path(&self) -> PathBuf {
        self.line_dir().join("index")
    }

    pub fn index_next_path(&self) -> PathBuf {
        self.line_dir().join("index.next")
    }

    pub fn ref_state(&self) -> Result<Ref, CoreError> {
        Ok(self.refs.read()?.unwrap_or(Ref::UNBORN))
    }

    pub fn head(&self) -> Result<ObjectId, CoreError> {
        Ok(self.ref_state()?.head)
    }

    pub fn read_index(&self) -> Result<Index, CoreError> {
        Index::read(&self.index_path(), self.line_id)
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

    pub fn blob_bytes(&self, id: ObjectId) -> Result<Vec<u8>, CoreError> {
        match self.store.read(id)? {
            Object::Blob(blob) => Ok(blob.into_bytes()),
            other => Err(CoreError::CorruptRef(format!(
                "expected blob, got {:?}: {id}",
                other.object_type()
            ))),
        }
    }

    /// Read the working tree as raw bytes, rejecting symlinks and reparse points.
    pub fn worktree_bytes(&self) -> Result<BTreeMap<String, Vec<u8>>, CoreError> {
        worktree::read_all_files(&self.root)
    }

    // ---------------------------------------------------------------- staging

    pub fn stage_file(&self, relative_path: &str) -> Result<IndexEntry, CoreError> {
        let relative = worktree::normalize_relative(relative_path)?;
        let _lock = self.lock()?;
        self.recover_locked()?;
        let mut index = self.read_index()?;
        let entry = self.stage_into_index(&mut index, &relative)?;
        self.write_index(&index)?;
        Ok(entry)
    }

    /// Stage files, or directories recursively. Returns the number of staged
    /// paths. Missing paths are an error (use `add_all_tracked` for deletions).
    pub fn add_paths(&self, paths: &[String]) -> Result<usize, CoreError> {
        let _lock = self.lock()?;
        self.recover_locked()?;
        let mut index = self.read_index()?;
        let mut count = 0;
        for path in paths {
            let relative = worktree::normalize_relative(path)?;
            let full = self.root.join(&relative);
            let metadata = match fs::symlink_metadata(&full) {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Err(CoreError::PathNotFound(relative))
                }
                Err(error) => return Err(error.into()),
            };
            if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
                return Err(CoreError::SymlinkUnsupported(relative));
            }
            if metadata.is_dir() {
                for file in worktree::list_files_under(&self.root, &relative)? {
                    self.stage_into_index(&mut index, &file)?;
                    count += 1;
                }
            } else if metadata.is_file() {
                self.stage_into_index(&mut index, &relative)?;
                count += 1;
            } else {
                return Err(CoreError::InvalidPath(relative));
            }
        }
        self.write_index(&index)?;
        Ok(count)
    }

    /// Stage modifications to tracked files and stage deletions of tracked
    /// files that no longer exist. Untracked files are never added.
    pub fn add_all_tracked(&self) -> Result<usize, CoreError> {
        let _lock = self.lock()?;
        self.recover_locked()?;
        let mut index = self.read_index()?;
        let paths: Vec<String> = index.entries().iter().map(|e| e.path.clone()).collect();
        let mut count = 0;
        for path in paths {
            let full = self.root.join(&path);
            match fs::symlink_metadata(&full) {
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || worktree::is_reparse_point(&metadata) =>
                {
                    return Err(CoreError::SymlinkUnsupported(path));
                }
                Ok(metadata) if metadata.is_file() => {
                    self.stage_into_index(&mut index, &path)?;
                    count += 1;
                }
                Ok(_) => return Err(CoreError::InvalidPath(path)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    index.remove(&path);
                    count += 1;
                }
                Err(error) => return Err(error.into()),
            }
        }
        self.write_index(&index)?;
        Ok(count)
    }

    fn stage_into_index(&self, index: &mut Index, relative: &str) -> Result<IndexEntry, CoreError> {
        validate_index_path(relative)?;
        let full = self.root.join(relative);
        let metadata = fs::symlink_metadata(&full)?;
        if metadata.file_type().is_symlink() || worktree::is_reparse_point(&metadata) {
            return Err(CoreError::SymlinkUnsupported(relative.to_owned()));
        }
        if !metadata.is_file() {
            return Err(CoreError::InvalidPath(relative.to_owned()));
        }
        let contents = fs::read(&full)?;
        let blob_id = self.store.write(&Object::Blob(Blob::new(contents)))?;
        let entry = IndexEntry::new(
            relative,
            file_mode(&metadata),
            blob_id,
            metadata.len(),
            metadata.modified().map(system_time_ns).unwrap_or(0),
            metadata.created().map(system_time_ns).unwrap_or(0),
            [0; 24],
            0,
        )?;
        index.upsert(entry.clone());
        Ok(entry)
    }

    fn write_index(&self, index: &Index) -> Result<(), CoreError> {
        let ref_state = self.ref_state()?;
        let mut next = index.clone();
        next.head = ref_state.head;
        next.index_generation = ref_state.generation;
        next.written_at_ns = now_ns();
        next.write(&self.index_path())?;
        Ok(())
    }

    // ---------------------------------------------------------------- status

    pub fn status(&self) -> Result<Status, CoreError> {
        let head = self.head()?;
        let index = self.read_index()?;
        let head_entries = self.head_tree_entries()?;

        let head_map: BTreeMap<&str, ObjectId> = head_entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry.blob_id))
            .collect();
        let index_map: BTreeMap<&str, &IndexEntry> = index
            .entries()
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();

        let mut staged = Vec::new();
        let mut paths = BTreeSet::new();
        paths.extend(head_map.keys().copied());
        paths.extend(index_map.keys().copied());
        for path in paths {
            match (head_map.get(path), index_map.get(path)) {
                (None, Some(_)) => staged.push(StatusEntry {
                    path: path.to_owned(),
                    kind: ChangeKind::Added,
                }),
                (Some(_), None) => staged.push(StatusEntry {
                    path: path.to_owned(),
                    kind: ChangeKind::Deleted,
                }),
                (Some(old), Some(new)) if *old != new.blob_id => staged.push(StatusEntry {
                    path: path.to_owned(),
                    kind: ChangeKind::Modified,
                }),
                _ => {}
            }
        }

        let mut unstaged = Vec::new();
        for entry in index.entries() {
            let full = self.root.join(&entry.path);
            match fs::symlink_metadata(&full) {
                Ok(metadata) if metadata.is_file() => {
                    if worktree::hash_file(&full)? != entry.blob_id {
                        unstaged.push(StatusEntry {
                            path: entry.path.clone(),
                            kind: ChangeKind::Modified,
                        });
                    }
                }
                Ok(_) => unstaged.push(StatusEntry {
                    path: entry.path.clone(),
                    kind: ChangeKind::Modified,
                }),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    unstaged.push(StatusEntry {
                        path: entry.path.clone(),
                        kind: ChangeKind::Deleted,
                    });
                }
                Err(error) => return Err(error.into()),
            }
        }

        let untracked = worktree::list_files(&self.root)?
            .into_iter()
            .filter(|path| !index_map.contains_key(path.as_str()))
            .collect();

        Ok(Status {
            head,
            staged,
            unstaged,
            untracked,
        })
    }

    // ---------------------------------------------------------------- commit

    pub fn commit(&self, message: &str) -> Result<ObjectId, CoreError> {
        if message.trim().is_empty() {
            return Err(CoreError::EmptyCommitMessage);
        }
        let _lock = self.lock()?;
        self.recover_locked()?;

        let ref_state = self.ref_state()?;
        let index = self.read_index()?;
        if index.entries().is_empty() {
            return Err(CoreError::NoChanges);
        }
        let tree_id = write_tree_from_index(&self.store, index.entries())?;

        let parents = if ref_state.head.is_zero() {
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
        let commit_id = self.store.write(&Object::Commit(commit))?;
        self.verify_object_graph(commit_id)?;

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
        next_index.write(&self.index_next_path())?;
        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::AfterIndexNextWrite)?;

        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::BeforeRefReplace)?;
        self.refs.update(ref_state.generation, commit_id)?;
        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::AfterRefReplace)?;

        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::BeforeIndexApply)?;
        atomic_replace(&self.index_next_path(), &self.index_path())?;
        #[cfg(feature = "fault")]
        fault::hit(FaultPoint::AfterIndexApply)?;
        let _ = crate::audit::record(&self.metro_dir, "commit", commit_id);
        Ok(commit_id)
    }

    // ---------------------------------------------------------------- history

    pub fn log(&self, max: usize) -> Result<Vec<LogEntry>, CoreError> {
        let mut out = Vec::new();
        let mut current = self.head()?;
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

    pub fn resolve_revision(&self, revision: &str) -> Result<ObjectId, CoreError> {
        let value = revision.trim();
        if value == "HEAD" || value == "@" {
            let head = self.head()?;
            if head.is_zero() {
                return Err(CoreError::UnbornHead);
            }
            return Ok(head);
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

    // ----------------------------------------------------------------- trees

    pub fn head_tree_entries(&self) -> Result<Vec<IndexEntry>, CoreError> {
        match self.head_commit()? {
            Some(commit) => self.flatten_tree(commit.tree()),
            None => Ok(Vec::new()),
        }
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

    pub fn tree_entries(&self, tree_id: ObjectId) -> Result<Vec<IndexEntry>, CoreError> {
        self.flatten_tree(tree_id)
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
        let _lock = self.lock()?;
        self.recover_locked()?;
        let target = self.resolve_revision(revision)?;
        let target_entries = match self.store.read(target)? {
            Object::Commit(commit) => self.flatten_tree(commit.tree())?,
            Object::Tree(_) => self.flatten_tree(target)?,
            other => {
                return Err(CoreError::InvalidRevision(format!(
                    "{revision} is a {:?}, not a commit or tree",
                    other.object_type()
                )))
            }
        };
        self.checkout_entries(&target_entries)
    }

    fn checkout_entries(&self, target_entries: &[IndexEntry]) -> Result<(), CoreError> {
        let index = self.read_index()?;
        let target_map: BTreeMap<&str, &IndexEntry> = target_entries
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();
        let index_map: BTreeMap<&str, &IndexEntry> = index
            .entries()
            .iter()
            .map(|entry| (entry.path.as_str(), entry))
            .collect();

        for entry in target_entries {
            if entry.mode == FileMode::Symlink {
                return Err(CoreError::SymlinkUnsupported(entry.path.clone()));
            }
            let full = self.root.join(&entry.path);
            match fs::symlink_metadata(&full) {
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || worktree::is_reparse_point(&metadata) =>
                {
                    return Err(CoreError::SymlinkUnsupported(entry.path.clone()));
                }
                Ok(metadata) if metadata.is_file() => {
                    if let Some(previous) = index_map.get(entry.path.as_str()) {
                        if worktree::hash_file(&full)? != previous.blob_id {
                            return Err(CoreError::DirtyWorktree(entry.path.clone()));
                        }
                    } else if worktree::hash_file(&full)? != entry.blob_id {
                        return Err(CoreError::UntrackedConflict(entry.path.clone()));
                    }
                }
                Ok(_) => return Err(CoreError::InvalidPath(entry.path.clone())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }

        for entry in target_entries {
            let full = self.root.join(&entry.path);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent)?;
            }
            let bytes = self.blob_bytes(entry.blob_id)?;
            atomic_write(&full, &bytes)?;
            apply_mode(&full, entry.mode)?;
        }

        for entry in index.entries() {
            if target_map.contains_key(entry.path.as_str()) {
                continue;
            }
            let full = self.root.join(&entry.path);
            match fs::symlink_metadata(&full) {
                Ok(metadata)
                    if metadata.file_type().is_symlink()
                        || worktree::is_reparse_point(&metadata) =>
                {
                    return Err(CoreError::SymlinkUnsupported(entry.path.clone()));
                }
                Ok(metadata) if metadata.is_file() => {
                    if worktree::hash_file(&full)? != entry.blob_id {
                        return Err(CoreError::DirtyWorktree(entry.path.clone()));
                    }
                }
                Ok(_) => return Err(CoreError::UntrackedConflict(entry.path.clone())),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
            match fs::remove_file(&full) {
                Ok(()) => {
                    if let Some(parent) = full.parent() {
                        prune_empty_dirs(&self.root, parent)?;
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error.into()),
            }
        }

        let ref_state = self.ref_state()?;
        let next = Index::new(
            self.line_id,
            ref_state.head,
            ref_state.generation,
            now_ns(),
            target_entries.to_vec(),
        )?;
        next.write(&self.index_path())?;
        Ok(())
    }

    // ----------------------------------------------------------------- reset

    pub fn reset_soft(&self, revision: &str) -> Result<(), CoreError> {
        self.reset(revision, false)
    }

    pub fn reset_mixed(&self, revision: &str) -> Result<(), CoreError> {
        self.reset(revision, true)
    }

    fn reset(&self, revision: &str, rebuild: bool) -> Result<(), CoreError> {
        let _lock = self.lock()?;
        self.recover_locked()?;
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
        next_index.write(&self.index_next_path())?;
        self.refs.update(ref_state.generation, target)?;
        atomic_replace(&self.index_next_path(), &self.index_path())?;
        let _ = crate::audit::record(&self.metro_dir, "reset", target);
        Ok(())
    }

    // ------------------------------------------------------------- recovery

    pub fn recover(&self) -> Result<(), CoreError> {
        let _lock = self.lock()?;
        self.recover_locked()
    }

    pub fn fsck(&self) -> Result<crate::fsck::FsckReport, CoreError> {
        crate::fsck::run(
            &self.store,
            &self.refs,
            &self.metro_dir,
            &self.index_path(),
            &self.index_next_path(),
            self.line_id,
        )
    }

    /// Rebuild the index from the current ref head. Staged changes are lost.
    pub fn rebuild_index_from_head(&self) -> Result<(), CoreError> {
        let _lock = self.lock()?;
        let ref_state = self.ref_state()?;
        let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
        rebuilt.write(&self.index_path())?;
        Ok(())
    }

    /// Delete leftover temp files. Returns how many were removed.
    pub fn prune_temp_files(&self) -> Result<usize, CoreError> {
        let _lock = self.lock()?;
        let mut count = 0;
        for path in self.store.list_temp_files()? {
            fs::remove_file(path)?;
            count += 1;
        }
        let tmp = self.metro_dir.join("tmp");
        if tmp.is_dir() {
            for entry in fs::read_dir(tmp)? {
                let entry = entry?;
                if entry.file_type()?.is_file() {
                    fs::remove_file(entry.path())?;
                    count += 1;
                }
            }
        }
        Ok(count)
    }

    fn lock(&self) -> Result<WriterLock, CoreError> {
        Ok(WriterLock::acquire_timeout(
            &self.metro_dir,
            self.lock_timeout,
        )?)
    }

    fn recover_locked(&self) -> Result<(), CoreError> {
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
                        "head object is unreadable: {error}"
                    )))
                }
            }
        }
        let index = if self.index_path().is_file() {
            Some(self.read_index()?)
        } else {
            None
        };
        let next = if self.index_next_path().is_file() {
            Some(Index::read(&self.index_next_path(), self.line_id)?)
        } else {
            None
        };

        let decision = recovery::decide(
            RefState {
                head: ref_state.head,
                generation: ref_state.generation,
            },
            index.map(|index| IndexState {
                head: index.head,
                generation: index.index_generation,
            }),
            next.map(|index| IndexState {
                head: index.head,
                generation: index.index_generation,
            }),
        );

        match decision {
            IndexRecovery::Nothing => Ok(()),
            IndexRecovery::ApplyNext => {
                atomic_replace(&self.index_next_path(), &self.index_path())?;
                Ok(())
            }
            IndexRecovery::DiscardNext => {
                remove_if_exists(&self.index_next_path())?;
                Ok(())
            }
            IndexRecovery::RebuildIndex => {
                let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
                rebuilt.write(&self.index_path())?;
                Ok(())
            }
            IndexRecovery::DiscardNextAndRebuildIndex => {
                remove_if_exists(&self.index_next_path())?;
                let rebuilt = self.rebuild_index(ref_state.head, ref_state.generation)?;
                rebuilt.write(&self.index_path())?;
                Ok(())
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
        let entries = self.flatten_tree(commit.tree())?;
        Index::new(self.line_id, head, generation, now_ns(), entries)
    }

    /// Verify every object reachable from `root` by reading and hashing it.
    fn verify_object_graph(&self, root: ObjectId) -> Result<(), CoreError> {
        let mut stack = vec![root];
        let mut visited = HashSet::new();
        while let Some(id) = stack.pop() {
            if !visited.insert(id) {
                continue;
            }
            match self.store.read(id)? {
                Object::Commit(commit) => {
                    stack.push(commit.tree());
                    for parent in commit.parents() {
                        stack.push(*parent);
                    }
                }
                Object::Tree(tree) => {
                    for entry in tree.entries() {
                        stack.push(entry.id);
                    }
                }
                Object::Blob(_) => {}
            }
        }
        Ok(())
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

    fn line_dir(&self) -> PathBuf {
        self.metro_dir.join("lines").join(self.line_id.to_hex())
    }
}

fn remove_if_exists(path: &Path) -> Result<(), CoreError> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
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
    use metro_domain::TreeEntryKind;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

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
}
