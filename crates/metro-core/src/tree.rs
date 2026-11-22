use std::collections::BTreeMap;

use metro_domain::{FileMode, Object, ObjectId, Tree, TreeEntry, TreeEntryKind, MAX_TREE_DEPTH};
use metro_storage::ObjectStore;

use crate::error::CoreError;
use crate::index::IndexEntry;

const MAX_PATH_BYTES: usize = 32_767;

/// A write sink for tree/commit objects. Implemented by `metro_vrw::Tx`.
///
/// `metro-storage::ObjectStore` is read-only since V5: it intentionally has no
/// `ObjectWriter` implementation.
pub trait ObjectWriter {
    fn write_object_deferred(&self, object: &Object) -> Result<ObjectId, CoreError>;
    fn write_object(&self, object: &Object) -> Result<ObjectId, CoreError>;
    fn flush_pending(&self) -> Result<(), CoreError>;
}

impl ObjectWriter for metro_vrw::Tx<'_> {
    fn write_object_deferred(&self, object: &Object) -> Result<ObjectId, CoreError> {
        Ok(self.write_object_deferred(object)?)
    }

    fn write_object(&self, object: &Object) -> Result<ObjectId, CoreError> {
        Ok(self.write_object(object)?)
    }

    fn flush_pending(&self) -> Result<(), CoreError> {
        self.flush_objects()?;
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MountEntry {
    pub path: String,
    pub head: ObjectId,
}

#[derive(Clone, Debug)]
enum Node {
    File {
        mode: FileMode,
        id: ObjectId,
        kind: TreeEntryKind,
    },
    Dir(BTreeMap<String, Node>),
    Mount {
        head: ObjectId,
    },
}

/// Build a nested tree from index entries and write it to the object store.
pub fn write_tree_from_index<W: ObjectWriter + ?Sized>(
    writer: &W,
    entries: &[IndexEntry],
) -> Result<ObjectId, CoreError> {
    write_tree_with_mounts(writer, entries, &[])
}

/// Build a tree from index entries plus Mount entries (sidelines).
pub fn write_tree_with_mounts<W: ObjectWriter + ?Sized>(
    writer: &W,
    entries: &[IndexEntry],
    mounts: &[MountEntry],
) -> Result<ObjectId, CoreError> {
    write_tree_with_limits(writer, entries, mounts, MAX_PATH_BYTES)
}

/// Build a tree with an explicit path-length limit.
pub fn write_tree_with_limits<W: ObjectWriter + ?Sized>(
    writer: &W,
    entries: &[IndexEntry],
    mounts: &[MountEntry],
    max_path_bytes: usize,
) -> Result<ObjectId, CoreError> {
    let mut root = BTreeMap::new();
    for entry in entries {
        if entry.path.len() > max_path_bytes {
            return Err(CoreError::InvalidPath(entry.path.clone()));
        }
        let components: Vec<&str> = entry.path.split('/').collect();
        if components.len() > MAX_TREE_DEPTH {
            return Err(CoreError::InvalidPath(entry.path.clone()));
        }
        insert(&mut root, &components, entry)?;
    }
    for mount in mounts {
        if mount.path.len() > max_path_bytes {
            return Err(CoreError::InvalidPath(mount.path.clone()));
        }
        let components: Vec<&str> = mount.path.split('/').collect();
        if components.len() > MAX_TREE_DEPTH {
            return Err(CoreError::InvalidPath(mount.path.clone()));
        }
        insert_mount(&mut root, &components, mount)?;
    }
    write_dir(writer, &root, 0)
}

fn insert(
    children: &mut BTreeMap<String, Node>,
    components: &[&str],
    entry: &IndexEntry,
) -> Result<(), CoreError> {
    let (name, rest) = components
        .split_first()
        .ok_or_else(|| CoreError::InvalidPath(entry.path.clone()))?;
    if rest.is_empty() {
        if children.contains_key(*name) {
            return Err(CoreError::InvalidPath(entry.path.clone()));
        }
        children.insert(
            (*name).to_owned(),
            Node::File {
                mode: entry.mode,
                id: entry.blob_id,
                kind: if entry.is_chunked() {
                    TreeEntryKind::ChunkList
                } else {
                    TreeEntryKind::Blob
                },
            },
        );
        return Ok(());
    }
    let child = children
        .entry((*name).to_owned())
        .or_insert_with(|| Node::Dir(BTreeMap::new()));
    match child {
        Node::Dir(children) => insert(children, rest, entry),
        Node::File { .. } | Node::Mount { .. } => Err(CoreError::InvalidPath(entry.path.clone())),
    }
}

fn insert_mount(
    children: &mut BTreeMap<String, Node>,
    components: &[&str],
    mount: &MountEntry,
) -> Result<(), CoreError> {
    let (name, rest) = components
        .split_first()
        .ok_or_else(|| CoreError::InvalidPath(mount.path.clone()))?;
    if rest.is_empty() {
        if children.contains_key(*name) {
            return Err(CoreError::InvalidPath(mount.path.clone()));
        }
        children.insert((*name).to_owned(), Node::Mount { head: mount.head });
        return Ok(());
    }
    let child = children
        .entry((*name).to_owned())
        .or_insert_with(|| Node::Dir(BTreeMap::new()));
    match child {
        Node::Dir(children) => insert_mount(children, rest, mount),
        Node::File { .. } | Node::Mount { .. } => Err(CoreError::InvalidPath(mount.path.clone())),
    }
}

fn write_dir<W: ObjectWriter + ?Sized>(
    writer: &W,
    children: &BTreeMap<String, Node>,
    depth: usize,
) -> Result<ObjectId, CoreError> {
    if depth > MAX_TREE_DEPTH {
        return Err(CoreError::InvalidPath(
            "tree depth limit exceeded".to_owned(),
        ));
    }
    let mut entries = Vec::with_capacity(children.len());
    for (name, node) in children {
        match node {
            Node::File { mode, id, kind } => {
                entries.push(TreeEntry::new(name.clone(), *mode, *kind, *id)?)
            }
            Node::Dir(children) => {
                let id = write_dir(writer, children, depth + 1)?;
                entries.push(TreeEntry::new(
                    name.clone(),
                    FileMode::Directory,
                    TreeEntryKind::Tree,
                    id,
                )?);
            }
            Node::Mount { head } => entries.push(TreeEntry::new(
                name.clone(),
                FileMode::Directory,
                TreeEntryKind::Mount,
                *head,
            )?),
        }
    }
    let tree = Tree::new(entries)?;
    writer.write_object_deferred(&Object::Tree(tree))
}

/// Flatten a tree into index entries. Stat fields are zeroed and must be
/// refreshed by `status` / `add`. Mount entries are skipped.
pub fn flatten_tree(
    store: &ObjectStore,
    tree_id: ObjectId,
    prefix: &str,
    out: &mut Vec<IndexEntry>,
) -> Result<(), CoreError> {
    let mut mounts = Vec::new();
    flatten_tree_at(store, tree_id, prefix, 0, out, &mut mounts)
}

/// Flatten a tree into files and Mount entries.
pub fn flatten_tree_with_mounts(
    store: &ObjectStore,
    tree_id: ObjectId,
) -> Result<(Vec<IndexEntry>, Vec<MountEntry>), CoreError> {
    let mut files = Vec::new();
    let mut mounts = Vec::new();
    flatten_tree_at(store, tree_id, "", 0, &mut files, &mut mounts)?;
    Ok((files, mounts))
}

fn flatten_tree_at(
    store: &ObjectStore,
    tree_id: ObjectId,
    prefix: &str,
    depth: usize,
    out: &mut Vec<IndexEntry>,
    mounts: &mut Vec<MountEntry>,
) -> Result<(), CoreError> {
    if depth > MAX_TREE_DEPTH {
        return Err(CoreError::CorruptIndex(
            "tree depth limit exceeded".to_owned(),
        ));
    }
    let object = store.read(tree_id)?;
    let tree = match object {
        Object::Tree(tree) => tree,
        _ => {
            return Err(CoreError::CorruptIndex(format!(
                "expected tree, got {:?}: {tree_id}",
                object.object_type()
            )))
        }
    };
    for entry in tree.entries() {
        let path = if prefix.is_empty() {
            entry.name.clone()
        } else {
            format!("{prefix}/{}", entry.name)
        };
        if path.len() > MAX_PATH_BYTES {
            return Err(CoreError::CorruptIndex(format!(
                "path too long: {} bytes",
                path.len()
            )));
        }
        match entry.kind {
            TreeEntryKind::Blob => {
                out.push(IndexEntry::from_tree(path, entry.mode, entry.id, false))
            }
            TreeEntryKind::ChunkList => {
                out.push(IndexEntry::from_tree(path, entry.mode, entry.id, true))
            }
            TreeEntryKind::Tree => flatten_tree_at(store, entry.id, &path, depth + 1, out, mounts)?,
            TreeEntryKind::Mount => mounts.push(MountEntry {
                path,
                head: entry.id,
            }),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use metro_domain::{Blob, FileMode, Object};
    use metro_test_support::StoreWriteExt;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-tree-test-{}-{}",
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

    fn store(dir: &TestDir) -> ObjectStore {
        ObjectStore::new(dir.0.join(".metro"), 1 << 20)
    }

    /// Test writer: `metro-storage` is read-only (V5), so tree tests write
    /// through the same primitive production uses.
    struct TestWriter(ObjectStore);

    impl ObjectWriter for TestWriter {
        fn write_object_deferred(&self, object: &Object) -> Result<ObjectId, CoreError> {
            Ok(metro_vrw::object::write_object(&self.0, object)?)
        }

        fn write_object(&self, object: &Object) -> Result<ObjectId, CoreError> {
            Ok(metro_vrw::object::write_object(&self.0, object)?)
        }

        fn flush_pending(&self) -> Result<(), CoreError> {
            Ok(())
        }
    }

    fn blob(store: &ObjectStore, contents: &[u8]) -> ObjectId {
        store
            .write(&Object::Blob(Blob::new(contents.to_vec())))
            .unwrap()
    }

    #[test]
    fn builds_nested_tree_and_flattens_it() {
        let dir = TestDir::new();
        let store = store(&dir);
        let writer = TestWriter(ObjectStore::new(dir.0.join(".metro"), 1 << 20));
        let a = blob(&store, b"a");
        let b = blob(&store, b"b");
        let entries = vec![
            IndexEntry::new("a.txt", FileMode::Regular, a, 1, 0, 0, [0; 24], 0).unwrap(),
            IndexEntry::new("dir/b.txt", FileMode::Regular, b, 1, 0, 0, [0; 24], 0).unwrap(),
        ];
        let root = write_tree_from_index(&writer, &entries).unwrap();
        let tree = match store.read(root).unwrap() {
            Object::Tree(tree) => tree,
            other => panic!("expected tree, got {other:?}"),
        };
        assert_eq!(tree.entries().len(), 2);
        assert_eq!(tree.entries()[0].name, "a.txt");
        assert_eq!(tree.entries()[1].name, "dir");
        assert_eq!(tree.entries()[1].kind, TreeEntryKind::Tree);

        let mut flattened = Vec::new();
        flatten_tree(&store, root, "", &mut flattened).unwrap();
        assert_eq!(flattened.len(), 2);
        assert_eq!(flattened[0].path, "a.txt");
        assert_eq!(flattened[0].blob_id, a);
        assert_eq!(flattened[1].path, "dir/b.txt");
        assert_eq!(flattened[1].blob_id, b);
    }

    #[test]
    fn rejects_paths_deeper_than_the_limit() {
        let dir = TestDir::new();
        let store = store(&dir);
        let writer = TestWriter(ObjectStore::new(dir.0.join(".metro"), 1 << 20));
        let a = blob(&store, b"a");
        let path = vec!["d"; metro_domain::MAX_TREE_DEPTH + 1].join("/");
        let entries =
            vec![IndexEntry::new(path, FileMode::Regular, a, 1, 0, 0, [0; 24], 0).unwrap()];
        assert!(matches!(
            write_tree_from_index(&writer, &entries),
            Err(CoreError::InvalidPath(_))
        ));
    }

    #[test]
    fn writes_and_flattens_mount_entries() {
        let dir = TestDir::new();
        let store = store(&dir);
        let writer = TestWriter(ObjectStore::new(dir.0.join(".metro"), 1 << 20));
        let a = blob(&store, b"a");
        let entries =
            vec![IndexEntry::new("a.txt", FileMode::Regular, a, 1, 0, 0, [0; 24], 0).unwrap()];
        let head = ObjectId::from_bytes([7; 32]);
        let mounts = vec![MountEntry {
            path: "sub".to_owned(),
            head,
        }];
        let root = write_tree_with_mounts(&writer, &entries, &mounts).unwrap();
        let (files, found_mounts) = flatten_tree_with_mounts(&store, root).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, "a.txt");
        assert_eq!(found_mounts.len(), 1);
        assert_eq!(found_mounts[0].path, "sub");
        assert_eq!(found_mounts[0].head, head);
    }

    #[test]
    fn mount_and_file_paths_conflict() {
        let dir = TestDir::new();
        let store = store(&dir);
        let writer = TestWriter(ObjectStore::new(dir.0.join(".metro"), 1 << 20));
        let a = blob(&store, b"a");
        let entries =
            vec![IndexEntry::new("sub/a.txt", FileMode::Regular, a, 1, 0, 0, [0; 24], 0).unwrap()];
        let mounts = vec![MountEntry {
            path: "sub".to_owned(),
            head: ObjectId::from_bytes([7; 32]),
        }];
        assert!(matches!(
            write_tree_with_mounts(&writer, &entries, &mounts),
            Err(CoreError::InvalidPath(_))
        ));
    }

    #[test]
    fn empty_index_builds_empty_tree() {
        let dir = TestDir::new();
        let store = store(&dir);
        let writer = TestWriter(ObjectStore::new(dir.0.join(".metro"), 1 << 20));
        let root = write_tree_from_index(&writer, &[]).unwrap();
        let tree = match store.read(root).unwrap() {
            Object::Tree(tree) => tree,
            other => panic!("expected tree, got {other:?}"),
        };
        assert!(tree.entries().is_empty());
    }
}
