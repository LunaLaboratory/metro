use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::Path;

use metro_domain::{FileMode, LineId, ObjectId};
use metro_format::object_id;

use crate::error::CoreError;

const INDEX_MAGIC: &[u8; 8] = b"METROIDX";
const INDEX_VERSION: u32 = 2;
const INDEX_VERSION_V1: u32 = 1;
const INDEX_HEADER_LEN_V1: usize = 8 + 4 + 16 + 32 + 8 + 8 + 4;
const INDEX_HEADER_LEN_V2: usize = INDEX_HEADER_LEN_V1 + 1;
const INDEX_CHECKSUM_LEN: usize = 32;
const MAX_INDEX_PATH_BYTES: u32 = 32_767;
const MAX_INDEX_ENTRIES: usize = 1_000_000;
const MAX_INDEX_FILE_BYTES: u64 = 1024 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct IndexEntry {
    pub path: String,
    pub mode: FileMode,
    pub blob_id: ObjectId,
    pub size: u64,
    pub mtime_ns: i64,
    pub ctime_ns: i64,
    pub file_id: [u8; 24],
    pub flags: u32,
}

impl IndexEntry {
    /// Typed blob id (M-14). `None` when the entry points at a chunk list.
    pub fn blob(&self) -> Option<metro_domain::BlobId> {
        (!self.is_chunked()).then(|| metro_domain::BlobId::from_object(self.blob_id))
    }

    /// Typed chunk-list id (M-14). `None` for a plain blob.
    pub fn chunk_list(&self) -> Option<metro_domain::ChunkListId> {
        self.is_chunked()
            .then(|| metro_domain::ChunkListId::from_object(self.blob_id))
    }

    /// Build an entry from an already-validated tree path.
    ///
    /// Tree decoding validates every entry name, so re-validating the joined
    /// path in `status` is redundant. The caller still checks the path length.
    pub(crate) fn from_tree(
        path: String,
        mode: FileMode,
        blob_id: ObjectId,
        chunked: bool,
    ) -> Self {
        Self {
            path,
            mode,
            blob_id,
            size: 0,
            mtime_ns: 0,
            ctime_ns: 0,
            file_id: [0; 24],
            flags: if chunked { 1 } else { 0 },
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new(
        path: impl Into<String>,
        mode: FileMode,
        blob_id: ObjectId,
        size: u64,
        mtime_ns: i64,
        ctime_ns: i64,
        file_id: [u8; 24],
        flags: u32,
    ) -> Result<Self, CoreError> {
        let path = path.into();
        validate_index_path(&path)?;
        if mode == FileMode::Directory {
            return Err(CoreError::InvalidPath(format!(
                "directory is not an index entry: {path}"
            )));
        }
        if flags & !1 != 0 {
            return Err(CoreError::CorruptIndex(format!(
                "unsupported flags: {flags} ({path})"
            )));
        }
        Ok(Self {
            path,
            mode,
            blob_id,
            size,
            mtime_ns,
            ctime_ns,
            file_id,
            flags,
        })
    }

    pub fn is_chunked(&self) -> bool {
        self.flags & 1 != 0
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Index {
    pub line_id: LineId,
    /// Commit the entries are based on (v2 `base_head`; v1 `head`).
    pub head: ObjectId,
    pub index_generation: u64,
    pub written_at_ns: i64,
    /// True when a v1 index was loaded and its base cannot be proven (M-21).
    pub base_assumed: bool,
    entries: Vec<IndexEntry>,
}

impl Index {
    pub fn empty(line_id: LineId) -> Self {
        Self {
            line_id,
            head: ObjectId::ZERO,
            index_generation: 0,
            written_at_ns: 0,
            base_assumed: false,
            entries: Vec::new(),
        }
    }

    /// Mark the base as assumed (v1 migration); chainable.
    pub fn with_base_assumed(mut self, assumed: bool) -> Self {
        self.base_assumed = assumed;
        self
    }

    pub fn new(
        line_id: LineId,
        head: ObjectId,
        index_generation: u64,
        written_at_ns: i64,
        mut entries: Vec<IndexEntry>,
    ) -> Result<Self, CoreError> {
        if entries.len() > MAX_INDEX_ENTRIES {
            return Err(CoreError::CorruptIndex(format!(
                "too many entries: {}",
                entries.len()
            )));
        }
        entries.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
        for pair in entries.windows(2) {
            if pair[0].path == pair[1].path {
                return Err(CoreError::CorruptIndex(format!(
                    "duplicate entry: {}",
                    pair[0].path
                )));
            }
        }
        let paths: std::collections::BTreeSet<&str> =
            entries.iter().map(|entry| entry.path.as_str()).collect();
        for entry in &entries {
            let mut start = 0;
            while let Some(position) = entry.path[start..].find('/') {
                let end = start + position;
                let ancestor = &entry.path[..end];
                if paths.contains(ancestor) {
                    return Err(CoreError::CorruptIndex(format!(
                        "path prefix conflict: {ancestor} and {}",
                        entry.path
                    )));
                }
                start = end + 1;
            }
        }
        if cfg!(windows) {
            check_case_collisions(&entries)?;
        }
        Ok(Self {
            line_id,
            head,
            index_generation,
            written_at_ns,
            base_assumed: false,
            entries,
        })
    }

    pub fn entries(&self) -> &[IndexEntry] {
        &self.entries
    }

    pub fn into_entries(self) -> Vec<IndexEntry> {
        self.entries
    }

    pub fn upsert(&mut self, entry: IndexEntry) {
        let path = entry.path.clone();
        self.entries
            .retain(|existing| existing.path != path && !paths_conflict(&existing.path, &path));
        self.entries.push(entry);
        self.entries
            .sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
    }

    /// Merge a batch of staged entries in one pass.
    ///
    /// `stage_files` calls this once per `add`; calling `upsert` per entry made
    /// `add` O(n^2) because every upsert re-sorted the whole index.
    pub fn merge_staged(&mut self, entries: Vec<IndexEntry>) -> Result<(), CoreError> {
        if entries.is_empty() {
            return Ok(());
        }
        let new_paths: HashSet<String> = entries.iter().map(|entry| entry.path.clone()).collect();
        let mut all: Vec<IndexEntry> = self.entries.drain(..).collect();
        all.extend(entries);
        all.sort_by(|left, right| left.path.as_bytes().cmp(right.path.as_bytes()));
        let mut merged: Vec<IndexEntry> = Vec::with_capacity(all.len());
        for entry in all {
            if let Some(last) = merged.last_mut() {
                if last.path == entry.path {
                    *last = entry;
                    continue;
                }
                if is_path_prefix(&last.path, &entry.path) {
                    if new_paths.contains(entry.path.as_str()) {
                        merged.pop();
                    } else {
                        continue;
                    }
                }
            }
            merged.push(entry);
        }
        let mut next = Index::new(
            self.line_id,
            self.head,
            self.index_generation,
            self.written_at_ns,
            merged,
        )?;
        next.base_assumed = self.base_assumed;
        *self = next;
        Ok(())
    }

    pub fn remove(&mut self, path: &str) {
        self.entries.retain(|entry| entry.path != path);
    }

    /// Remove an exact path and everything below it (used when a directory
    /// becomes a sideline Mount).
    pub fn remove_prefix(&mut self, prefix: &str) {
        let with_slash = format!("{prefix}/");
        self.entries
            .retain(|entry| entry.path != prefix && !entry.path.starts_with(&with_slash));
    }

    pub fn encode(&self) -> Result<Vec<u8>, CoreError> {
        if self.entries.len() > MAX_INDEX_ENTRIES {
            return Err(CoreError::CorruptIndex(format!(
                "too many entries: {}",
                self.entries.len()
            )));
        }
        if let Some(entry) = self.entries.iter().find(|entry| entry.flags & !1 != 0) {
            return Err(CoreError::CorruptIndex(format!(
                "unsupported flags: {} ({})",
                entry.flags, entry.path
            )));
        }
        check_case_collisions(&self.entries)?;
        let entry_count = u32::try_from(self.entries.len())
            .map_err(|_| CoreError::CorruptIndex("too many entries".to_owned()))?;
        let mut writer = Writer::default();
        writer.put_bytes(INDEX_MAGIC);
        writer.put_u32(INDEX_VERSION);
        writer.put_bytes(self.line_id.as_bytes());
        writer.put_bytes(self.head.as_bytes());
        writer.put_u64(self.index_generation);
        writer.put_i64(self.written_at_ns);
        writer.put_bytes(&[u8::from(self.base_assumed)]);
        writer.put_u32(entry_count);
        for entry in &self.entries {
            writer.put_string(&entry.path);
            writer.put_u32(entry.mode.as_u32());
            writer.put_bytes(entry.blob_id.as_bytes());
            writer.put_u64(entry.size);
            writer.put_i64(entry.mtime_ns);
            writer.put_i64(entry.ctime_ns);
            writer.put_bytes(&entry.file_id);
            writer.put_u32(entry.flags);
        }
        let mut bytes = writer.into_inner();
        let checksum = object_id(&bytes);
        bytes.extend_from_slice(checksum.as_bytes());
        Ok(bytes)
    }

    pub fn decode(bytes: &[u8], line_id: LineId) -> Result<Self, CoreError> {
        if bytes.len() < INDEX_HEADER_LEN_V1 + INDEX_CHECKSUM_LEN {
            return Err(CoreError::CorruptIndex("index is too short".to_owned()));
        }
        let payload_len = bytes.len() - INDEX_CHECKSUM_LEN;
        let expected_checksum = object_id(&bytes[..payload_len]);
        if expected_checksum.as_bytes() != &bytes[payload_len..] {
            return Err(CoreError::CorruptIndex("checksum mismatch".to_owned()));
        }
        let mut reader = Reader::new(&bytes[..payload_len]);
        if reader.read_bytes(8)? != INDEX_MAGIC {
            return Err(CoreError::CorruptIndex("bad magic".to_owned()));
        }
        let version = reader.read_u32()?;
        if version != INDEX_VERSION && version != INDEX_VERSION_V1 {
            return Err(CoreError::CorruptIndex(format!(
                "unsupported version: {version}"
            )));
        }
        if version == INDEX_VERSION && bytes.len() < INDEX_HEADER_LEN_V2 + INDEX_CHECKSUM_LEN {
            return Err(CoreError::CorruptIndex("index is too short".to_owned()));
        }
        let stored_line_id = reader.read_line_id()?;
        if stored_line_id != line_id {
            return Err(CoreError::CorruptIndex("line id mismatch".to_owned()));
        }
        let head = reader.read_object_id()?;
        let index_generation = reader.read_u64()?;
        let written_at_ns = reader.read_i64()?;
        let base_assumed = if version == INDEX_VERSION_V1 {
            // v1 overwrote `head` on every save, so its base cannot be proven.
            true
        } else {
            reader.read_bytes(1)?[0] != 0
        };
        let entry_count = reader.read_u32()? as usize;
        if entry_count > MAX_INDEX_ENTRIES {
            return Err(CoreError::CorruptIndex(format!(
                "too many entries: {entry_count}"
            )));
        }
        // Minimum encoded entry: path len (4) + 1 path byte + mode (4) +
        // blob (32) + size (8) + mtime (8) + ctime (8) + file_id (24) + flags (4).
        const MIN_ENTRY_BYTES: usize = 4 + 1 + 4 + 32 + 8 + 8 + 8 + 24 + 4;
        let needed = entry_count.saturating_mul(MIN_ENTRY_BYTES);
        if needed > reader.remaining() {
            return Err(CoreError::CorruptIndex(format!(
                "entry count {entry_count} needs {needed} bytes, {} left",
                reader.remaining()
            )));
        }
        let mut entries = Vec::with_capacity(entry_count);
        for _ in 0..entry_count {
            let path = reader.read_string()?;
            let mode = FileMode::from_u32(reader.read_u32()?)?;
            let blob_id = reader.read_object_id()?;
            let size = reader.read_u64()?;
            let mtime_ns = reader.read_i64()?;
            let ctime_ns = reader.read_i64()?;
            let mut file_id = [0u8; 24];
            file_id.copy_from_slice(reader.read_bytes(24)?);
            let flags = reader.read_u32()?;
            if flags & !1 != 0 {
                return Err(CoreError::CorruptIndex(format!(
                    "unsupported flags: {flags} ({path})"
                )));
            }
            entries.push(IndexEntry::new(
                path, mode, blob_id, size, mtime_ns, ctime_ns, file_id, flags,
            )?);
        }
        reader.finish()?;
        for pair in entries.windows(2) {
            match pair[0].path.as_bytes().cmp(pair[1].path.as_bytes()) {
                Ordering::Less => {}
                Ordering::Equal => {
                    return Err(CoreError::CorruptIndex(format!(
                        "duplicate entry: {}",
                        pair[0].path
                    )))
                }
                Ordering::Greater => {
                    return Err(CoreError::CorruptIndex(format!(
                        "entries are not sorted: {} before {}",
                        pair[0].path, pair[1].path
                    )))
                }
            }
        }
        let index = Self::new(line_id, head, index_generation, written_at_ns, entries)?
            .with_base_assumed(base_assumed);
        Ok(index)
    }

    pub fn read(path: &Path, line_id: LineId) -> Result<Self, CoreError> {
        let metadata = match fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Self::empty(line_id))
            }
            Err(error) => return Err(error.into()),
        };
        if metadata.len() > MAX_INDEX_FILE_BYTES {
            return Err(CoreError::CorruptIndex(format!(
                "index file is too large: {} bytes",
                metadata.len()
            )));
        }
        let bytes = fs::read(path)?;
        Self::decode(&bytes, line_id)
    }

    pub fn write(&self, path: &Path) -> Result<(), CoreError> {
        self.write_with(path, metro_storage::Durability::Critical)
    }

    pub fn write_with(
        &self,
        path: &Path,
        durability: metro_storage::Durability,
    ) -> Result<(), CoreError> {
        metro_vrw::atomic_write_with(path, &self.encode()?, durability)?;
        Ok(())
    }
}

fn check_case_collisions(entries: &[IndexEntry]) -> Result<(), CoreError> {
    if !cfg!(windows) {
        return Ok(());
    }
    let mut seen: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
    for entry in entries {
        let key = entry.path.to_lowercase();
        if let Some(previous) = seen.insert(key, entry.path.as_str()) {
            if previous != entry.path {
                return Err(CoreError::CorruptIndex(format!(
                    "case collision: {previous} and {}",
                    entry.path
                )));
            }
        }
    }
    Ok(())
}

fn is_path_prefix(prefix: &str, path: &str) -> bool {
    path.len() > prefix.len() && path.starts_with(prefix) && path.as_bytes()[prefix.len()] == b'/'
}

fn paths_conflict(left: &str, right: &str) -> bool {
    is_path_prefix(left, right) || is_path_prefix(right, left)
}

pub(crate) fn validate_index_path(path: &str) -> Result<(), CoreError> {
    if path.is_empty()
        || path.len() > MAX_INDEX_PATH_BYTES as usize
        || path.starts_with('/')
        || path.starts_with("//")
        || path.ends_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path.starts_with(".metro")
    {
        return Err(CoreError::InvalidPath(path.to_owned()));
    }
    for component in path.split('/') {
        if component.is_empty() || component == "." || component == ".." {
            return Err(CoreError::InvalidPath(path.to_owned()));
        }
        metro_domain::validate_component(component)
            .map_err(|_| CoreError::InvalidPath(path.to_owned()))?;
    }
    Ok(())
}

#[derive(Default)]
struct Writer {
    bytes: Vec<u8>,
}

impl Writer {
    fn into_inner(self) -> Vec<u8> {
        self.bytes
    }

    fn put_bytes(&mut self, bytes: &[u8]) {
        self.bytes.extend_from_slice(bytes);
    }

    fn put_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_string(&mut self, value: &str) {
        let bytes = value.as_bytes();
        self.put_u32(bytes.len() as u32);
        self.put_bytes(bytes);
    }
}

struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
}

impl<'a> Reader<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, position: 0 }
    }

    fn finish(&self) -> Result<(), CoreError> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(CoreError::CorruptIndex(format!(
                "trailing bytes: {}",
                self.bytes.len() - self.position
            )))
        }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], CoreError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or_else(|| CoreError::CorruptIndex("length overflow".to_owned()))?;
        if end > self.bytes.len() {
            return Err(CoreError::CorruptIndex("index is too short".to_owned()));
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn read_u32(&mut self) -> Result<u32, CoreError> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u64(&mut self) -> Result<u64, CoreError> {
        let bytes = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_i64(&mut self) -> Result<i64, CoreError> {
        let bytes = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_string(&mut self) -> Result<String, CoreError> {
        let len = self.read_u32()?;
        if len > MAX_INDEX_PATH_BYTES {
            return Err(CoreError::CorruptIndex("path too long".to_owned()));
        }
        let bytes = self.read_bytes(len as usize)?;
        String::from_utf8(bytes.to_vec())
            .map_err(|_| CoreError::CorruptIndex("invalid UTF-8 path".to_owned()))
    }

    fn read_object_id(&mut self) -> Result<ObjectId, CoreError> {
        let bytes = self.read_bytes(32)?;
        let mut id = [0u8; 32];
        id.copy_from_slice(bytes);
        Ok(ObjectId::from_bytes(id))
    }

    fn read_line_id(&mut self) -> Result<LineId, CoreError> {
        let bytes = self.read_bytes(16)?;
        let mut id = [0u8; 16];
        id.copy_from_slice(bytes);
        Ok(LineId::from_bytes(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-index-test-{}-{}",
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

    fn entry(path: &str) -> IndexEntry {
        IndexEntry::new(
            path,
            FileMode::Regular,
            ObjectId::from_bytes([1; 32]),
            3,
            10,
            11,
            [0; 24],
            0,
        )
        .unwrap()
    }

    #[test]
    fn encode_decode_roundtrip() {
        let index = Index::new(
            LineId::ZERO,
            ObjectId::from_bytes([2; 32]),
            3,
            100,
            vec![entry("a.txt"), entry("dir/b.txt")],
        )
        .unwrap();
        let bytes = index.encode().unwrap();
        assert_eq!(Index::decode(&bytes, LineId::ZERO).unwrap(), index);
    }

    #[test]
    fn write_read_and_upsert() {
        let dir = TestDir::new();
        let path = dir.0.join("index");
        let mut index = Index::empty(LineId::ZERO);
        index.upsert(entry("a.txt"));
        index.upsert(entry("a.txt"));
        index.write(&path).unwrap();
        let mut loaded = Index::read(&path, LineId::ZERO).unwrap();
        assert_eq!(loaded.entries().len(), 1);
        loaded.remove("a.txt");
        assert!(loaded.entries().is_empty());
    }

    #[test]
    fn detects_checksum_corruption() {
        let index = Index::new(LineId::ZERO, ObjectId::ZERO, 0, 0, vec![entry("a.txt")]).unwrap();
        let mut bytes = index.encode().unwrap();
        let last = bytes.len() - 1;
        bytes[last] ^= 0xff;
        assert!(matches!(
            Index::decode(&bytes, LineId::ZERO),
            Err(CoreError::CorruptIndex(message)) if message == "checksum mismatch"
        ));
    }

    #[test]
    fn rejects_unsafe_paths() {
        for path in ["", "/a", "a/", "../a", "a/../../b", "a\\b", ".metro/x"] {
            assert!(
                IndexEntry::new(path, FileMode::Regular, ObjectId::ZERO, 0, 0, 0, [0; 24], 0)
                    .is_err()
            );
        }
    }

    #[test]
    fn rejects_windows_unsafe_paths() {
        for path in ["CON", "a/NUL.txt", "a:b", "a/b.", "a/b "] {
            assert!(
                IndexEntry::new(path, FileMode::Regular, ObjectId::ZERO, 0, 0, 0, [0; 24], 0)
                    .is_err(),
                "{path} should be rejected"
            );
        }
    }

    fn raw_index(entries: &[IndexEntry]) -> Vec<u8> {
        let mut writer = Writer::default();
        writer.put_bytes(INDEX_MAGIC);
        writer.put_u32(INDEX_VERSION);
        writer.put_bytes(LineId::ZERO.as_bytes());
        writer.put_bytes(ObjectId::ZERO.as_bytes());
        writer.put_u64(0);
        writer.put_i64(0);
        writer.put_bytes(&[0]);
        writer.put_u32(entries.len() as u32);
        for entry in entries {
            writer.put_string(&entry.path);
            writer.put_u32(entry.mode.as_u32());
            writer.put_bytes(entry.blob_id.as_bytes());
            writer.put_u64(entry.size);
            writer.put_i64(entry.mtime_ns);
            writer.put_i64(entry.ctime_ns);
            writer.put_bytes(&entry.file_id);
            writer.put_u32(entry.flags);
        }
        let mut bytes = writer.into_inner();
        let checksum = object_id(&bytes);
        bytes.extend_from_slice(checksum.as_bytes());
        bytes
    }

    #[test]
    fn decode_rejects_unsorted_entries() {
        let bytes = raw_index(&[entry("b.txt"), entry("a.txt")]);
        assert!(matches!(
            Index::decode(&bytes, LineId::ZERO),
            Err(CoreError::CorruptIndex(message)) if message.contains("not sorted")
        ));
    }

    #[test]
    fn decode_rejects_nonzero_flags() {
        let mut flagged = entry("a.txt");
        flagged.flags = 2;
        let bytes = raw_index(&[flagged]);
        assert!(matches!(
            Index::decode(&bytes, LineId::ZERO),
            Err(CoreError::CorruptIndex(message)) if message.contains("flags")
        ));
    }

    #[test]
    fn decode_rejects_impossible_entry_count() {
        let mut writer = Writer::default();
        writer.put_bytes(INDEX_MAGIC);
        writer.put_u32(INDEX_VERSION);
        writer.put_bytes(LineId::ZERO.as_bytes());
        writer.put_bytes(ObjectId::ZERO.as_bytes());
        writer.put_u64(0);
        writer.put_i64(0);
        writer.put_bytes(&[0]);
        writer.put_u32(1_000_000);
        let mut bytes = writer.into_inner();
        let checksum = object_id(&bytes);
        bytes.extend_from_slice(checksum.as_bytes());
        assert!(matches!(
            Index::decode(&bytes, LineId::ZERO),
            Err(CoreError::CorruptIndex(message)) if message.contains("needs")
        ));
    }

    #[test]
    fn rejects_prefix_conflicting_paths() {
        let result = Index::new(
            LineId::ZERO,
            ObjectId::ZERO,
            0,
            0,
            vec![entry("node"), entry("node/x")],
        );
        assert!(matches!(
            result,
            Err(CoreError::CorruptIndex(message)) if message.contains("prefix conflict")
        ));
    }

    #[test]
    fn merge_staged_replaces_paths_and_resolves_prefix_conflicts() {
        let mut index = Index::new(
            LineId::ZERO,
            ObjectId::ZERO,
            0,
            0,
            vec![entry("a"), entry("node/x"), entry("z")],
        )
        .unwrap();

        index.merge_staged(vec![entry("node")]).unwrap();
        assert_eq!(
            index
                .entries()
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "node", "z"]
        );

        index.merge_staged(vec![entry("node/x")]).unwrap();
        assert_eq!(
            index
                .entries()
                .iter()
                .map(|e| e.path.as_str())
                .collect::<Vec<_>>(),
            vec!["a", "node/x", "z"]
        );

        let mut replacement = entry("a");
        replacement.blob_id = ObjectId::from_bytes([9u8; 32]);
        index.merge_staged(vec![replacement]).unwrap();
        assert_eq!(index.entries().len(), 3);
        assert_eq!(
            index
                .entries()
                .iter()
                .find(|e| e.path == "a")
                .unwrap()
                .blob_id,
            ObjectId::from_bytes([9u8; 32])
        );
    }

    #[test]
    fn upsert_drops_prefix_conflicts() {
        let mut index =
            Index::new(LineId::ZERO, ObjectId::ZERO, 0, 0, vec![entry("node")]).unwrap();
        index.upsert(entry("node/x"));
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].path, "node/x");

        index.upsert(entry("node"));
        assert_eq!(index.entries().len(), 1);
        assert_eq!(index.entries()[0].path, "node");
    }

    #[test]
    fn encode_rejects_nonzero_flags() {
        let mut flagged = entry("a.txt");
        flagged.flags = 2;
        let index = Index::new(LineId::ZERO, ObjectId::ZERO, 0, 0, vec![flagged]).unwrap();
        assert!(matches!(
            index.encode(),
            Err(CoreError::CorruptIndex(message)) if message.contains("flags")
        ));
    }

    #[test]
    fn v1_index_is_marked_base_assumed_and_v2_roundtrips() {
        let line = LineId::from_bytes([1; 16]);
        let index = Index::new(
            line,
            ObjectId::from_bytes([3; 32]),
            4,
            5,
            vec![entry("a.txt")],
        )
        .unwrap();
        let v2 = index.encode().unwrap();
        let decoded = Index::decode(&v2, line).unwrap();
        assert!(!decoded.base_assumed);
        assert_eq!(decoded.head, index.head);
        assert_eq!(decoded.index_generation, 4);

        // Downgrade the bytes to v1: drop the `base_assumed` byte (offset 76)
        // and rewrite the version + checksum.
        let mut v1 = v2.clone();
        v1.remove(76);
        v1[8..12].copy_from_slice(&1u32.to_le_bytes());
        let payload = v1.len() - INDEX_CHECKSUM_LEN;
        let checksum = object_id(&v1[..payload]);
        v1[payload..].copy_from_slice(checksum.as_bytes());

        let decoded = Index::decode(&v1, line).unwrap();
        assert!(decoded.base_assumed);
        assert_eq!(decoded.head, index.head);
    }

    #[test]
    fn rejects_case_collisions_on_windows() {
        if !cfg!(windows) {
            return;
        }
        let result = Index::new(
            LineId::ZERO,
            ObjectId::ZERO,
            0,
            0,
            vec![entry("A.txt"), entry("a.txt")],
        );
        assert!(matches!(result, Err(CoreError::CorruptIndex(_))));
    }
}
