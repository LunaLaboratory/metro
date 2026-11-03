use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use metro_domain::{Blob, Commit, FileMode, Identity, LineId, Object, ObjectId};
use metro_format::object_id;
#[cfg(feature = "fault")]
use metro_storage::fault::{self, FaultPoint};
use metro_storage::{atomic_replace, ObjectStore, WriterLock};

use crate::config::RepoConfig;
use crate::error::CoreError;
use crate::index::{validate_index_path, Index, IndexEntry};
use crate::recovery::{self, IndexRecovery, IndexState, RefState};
use crate::refs::{Ref, RefStore};
use crate::tree::{flatten_tree, write_tree_from_index};

static LINE_ID_COUNTER: AtomicU64 = AtomicU64::new(0);

#[derive(Debug)]
pub struct Repository {
    root: PathBuf,
    metro_dir: PathBuf,
    config: RepoConfig,
    store: ObjectStore,
    refs: RefStore,
    line_id: LineId,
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
        })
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

    pub fn stage_file(&self, relative_path: &str) -> Result<IndexEntry, CoreError> {
        validate_index_path(relative_path)?;
        let _lock = WriterLock::acquire(&self.metro_dir)?;
        self.recover_locked()?;

        let full_path = self.root.join(relative_path);
        let metadata = fs::symlink_metadata(&full_path)?;
        if metadata.file_type().is_symlink() {
            return Err(CoreError::NotImplemented("symlink staging"));
        }
        if !metadata.is_file() {
            return Err(CoreError::InvalidPath(relative_path.to_owned()));
        }

        let contents = fs::read(&full_path)?;
        let blob_id = self.store.write(&Object::Blob(Blob::new(contents)))?;
        let entry = IndexEntry::new(
            relative_path,
            file_mode(&metadata),
            blob_id,
            metadata.len(),
            metadata.modified().map(system_time_ns).unwrap_or(0),
            metadata.created().map(system_time_ns).unwrap_or(0),
            [0; 24],
            0,
        )?;

        let ref_state = self.ref_state()?;
        let mut index = self.read_index()?;
        index.head = ref_state.head;
        index.index_generation = ref_state.generation;
        index.written_at_ns = now_ns();
        index.upsert(entry.clone());
        index.write(&self.index_path())?;
        Ok(entry)
    }

    pub fn commit(&self, message: &str) -> Result<ObjectId, CoreError> {
        let _lock = WriterLock::acquire(&self.metro_dir)?;
        self.recover_locked()?;

        let ref_state = self.ref_state()?;
        let index = self.read_index()?;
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
        Ok(commit_id)
    }

    pub fn recover(&self) -> Result<(), CoreError> {
        let _lock = WriterLock::acquire(&self.metro_dir)?;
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

    fn recover_locked(&self) -> Result<(), CoreError> {
        let ref_state = self.ref_state()?;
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
        let mut entries = Vec::new();
        flatten_tree(&self.store, commit.tree(), "", &mut entries)?;
        Index::new(self.line_id, head, generation, now_ns(), entries)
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

#[cfg(test)]
mod tests {
    use super::*;
    use metro_domain::{Object, TreeEntryKind};
    use std::fs;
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
        fs::write(dir.0.join("hello.txt"), b"hello\n").unwrap();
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
    fn rebuilds_index_from_tree() {
        let dir = TestDir::new();
        let repo = init(&dir);
        fs::write(dir.0.join("hello.txt"), b"hello\n").unwrap();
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
        fs::write(dir.0.join("hello.txt"), b"hello\n").unwrap();
        repo.stage_file("hello.txt").unwrap();
        let commit_id = repo.commit("first").unwrap();

        let ref_state = repo.ref_state().unwrap();
        let mut index = repo.read_index().unwrap();
        index.head = commit_id;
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
        fs::write(dir.0.join("hello.txt"), b"hello\n").unwrap();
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
