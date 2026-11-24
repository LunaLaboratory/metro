#![forbid(unsafe_code)]

//! Domain types for metro.
//!
//! This crate intentionally has no dependency on the filesystem, wall clock,
//! OS-specific path types, or external crates. Wire encoding lives in
//! `metro-format`; persistence lives in `metro-storage`.

use std::cmp::Ordering;
use std::fmt;

pub const OBJECT_ID_LEN: usize = 32;
pub const LINE_ID_LEN: usize = 16;
pub const MAX_PARENTS: usize = 16;
pub const MAX_MESSAGE_BYTES: usize = 1024 * 1024;
pub const MAX_TREE_ENTRIES: usize = 1_000_000;
pub const MAX_TREE_DEPTH: usize = 1024;

const HEX: &[u8; 16] = b"0123456789abcdef";

fn encode_hex(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if value.len() % 2 != 0 {
        return None;
    }
    let mut out = Vec::with_capacity(value.len() / 2);
    let bytes = value.as_bytes();
    let mut index = 0;
    while index < bytes.len() {
        let high = hex_value(bytes[index])?;
        let low = hex_value(bytes[index + 1])?;
        out.push((high << 4) | low);
        index += 2;
    }
    Some(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// A content-addressed object identifier: 32 raw BLAKE3-256 bytes.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ObjectId([u8; OBJECT_ID_LEN]);

impl ObjectId {
    pub const ZERO: Self = Self([0; OBJECT_ID_LEN]);

    pub const fn from_bytes(bytes: [u8; OBJECT_ID_LEN]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; OBJECT_ID_LEN] {
        &self.0
    }

    pub fn is_zero(&self) -> bool {
        self.0.iter().all(|byte| *byte == 0)
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    /// Parse `b3:<64 hex>` or `<64 hex>`.
    pub fn from_hex(value: &str) -> Result<Self, DomainError> {
        let value = value.strip_prefix("b3:").unwrap_or(value);
        if value.len() != OBJECT_ID_LEN * 2 {
            return Err(DomainError::InvalidObjectIdHex);
        }
        let bytes = decode_hex(value).ok_or(DomainError::InvalidObjectIdHex)?;
        let mut id = [0u8; OBJECT_ID_LEN];
        id.copy_from_slice(&bytes);
        Ok(Self(id))
    }
}

impl fmt::Display for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "b3:{}", self.to_hex())
    }
}

/// Typed object ids (M-14).
///
/// The wire format is unchanged: these are newtypes over `ObjectId` used at
/// boundaries where the object kind is known (refs point at commits, a commit's
/// tree, tree entries' blobs). They prevent passing a blob where a commit is
/// expected; `fsck` and runtime reads still validate the actual object kind.
macro_rules! typed_object_id {
    ($name:ident) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
        pub struct $name(ObjectId);

        impl $name {
            pub const ZERO: Self = Self(ObjectId::ZERO);

            pub const fn from_object(id: ObjectId) -> Self {
                Self(id)
            }

            pub const fn as_object(self) -> ObjectId {
                self.0
            }

            pub fn is_zero(self) -> bool {
                self.0.is_zero()
            }
        }

        impl From<ObjectId> for $name {
            fn from(id: ObjectId) -> Self {
                Self(id)
            }
        }

        impl From<$name> for ObjectId {
            fn from(id: $name) -> Self {
                id.0
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.fmt(f)
            }
        }
    };
}

typed_object_id!(CommitId);
typed_object_id!(TreeId);
typed_object_id!(BlobId);
typed_object_id!(ChunkListId);

impl fmt::Debug for ObjectId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ObjectId(b3:{})", self.to_hex())
    }
}

/// 128-bit line identifier.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct LineId([u8; LINE_ID_LEN]);

impl LineId {
    pub const ZERO: Self = Self([0; LINE_ID_LEN]);

    pub const fn from_bytes(bytes: [u8; LINE_ID_LEN]) -> Self {
        Self(bytes)
    }

    pub const fn as_bytes(&self) -> &[u8; LINE_ID_LEN] {
        &self.0
    }

    pub fn to_hex(&self) -> String {
        encode_hex(&self.0)
    }

    pub fn from_hex(value: &str) -> Result<Self, DomainError> {
        if value.len() != LINE_ID_LEN * 2 {
            return Err(DomainError::InvalidLineIdHex);
        }
        let bytes = decode_hex(value).ok_or(DomainError::InvalidLineIdHex)?;
        let mut id = [0u8; LINE_ID_LEN];
        id.copy_from_slice(&bytes);
        Ok(Self(id))
    }
}

impl fmt::Display for LineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for LineId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "LineId({})", self.to_hex())
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectType {
    Commit = 1,
    Tree = 2,
    Blob = 3,
    ChunkList = 5,
}

impl ObjectType {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(value: u8) -> Result<Self, DomainError> {
        match value {
            1 => Ok(Self::Commit),
            2 => Ok(Self::Tree),
            3 => Ok(Self::Blob),
            5 => Ok(Self::ChunkList),
            other => Err(DomainError::UnsupportedObjectType(other)),
        }
    }
}

#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileMode {
    Regular = 0o100644,
    Executable = 0o100755,
    Symlink = 0o120000,
    Directory = 0o040000,
}

impl FileMode {
    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    pub const fn from_u32(value: u32) -> Result<Self, DomainError> {
        match value {
            0o100644 => Ok(Self::Regular),
            0o100755 => Ok(Self::Executable),
            0o120000 => Ok(Self::Symlink),
            0o040000 => Ok(Self::Directory),
            other => Err(DomainError::InvalidFileMode(other)),
        }
    }
}

#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TreeEntryKind {
    Blob = 1,
    Tree = 2,
    Mount = 3,
    ChunkList = 4,
}

impl TreeEntryKind {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn from_u8(value: u8) -> Result<Self, DomainError> {
        match value {
            1 => Ok(Self::Blob),
            2 => Ok(Self::Tree),
            3 => Ok(Self::Mount),
            4 => Ok(Self::ChunkList),
            other => Err(DomainError::UnsupportedTreeEntryKind(other)),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TreeEntry {
    pub name: String,
    pub mode: FileMode,
    pub kind: TreeEntryKind,
    pub id: ObjectId,
}

impl TreeEntry {
    pub fn new(
        name: impl Into<String>,
        mode: FileMode,
        kind: TreeEntryKind,
        id: ObjectId,
    ) -> Result<Self, DomainError> {
        let name = name.into();
        validate_entry_name(&name)?;
        match (kind, mode) {
            (TreeEntryKind::Tree, FileMode::Directory) => {}
            (TreeEntryKind::Tree, _) => return Err(DomainError::InvalidTreeEntryMode),
            (TreeEntryKind::Mount, FileMode::Directory) => {}
            (TreeEntryKind::Mount, _) => return Err(DomainError::InvalidTreeEntryMode),
            (TreeEntryKind::ChunkList, FileMode::Directory) => {
                return Err(DomainError::InvalidTreeEntryMode)
            }
            (TreeEntryKind::ChunkList, _) => {}
            (TreeEntryKind::Blob, FileMode::Directory) => {
                return Err(DomainError::InvalidTreeEntryMode)
            }
            (TreeEntryKind::Blob, _) => {}
        }
        Ok(Self {
            name,
            mode,
            kind,
            id,
        })
    }

    /// Typed id when this entry is a blob (M-14).
    pub fn blob_id(&self) -> Option<BlobId> {
        matches!(self.kind, TreeEntryKind::Blob).then(|| BlobId::from_object(self.id))
    }

    /// Typed id when this entry is a subtree (M-14).
    pub fn tree_id(&self) -> Option<TreeId> {
        matches!(self.kind, TreeEntryKind::Tree).then(|| TreeId::from_object(self.id))
    }

    /// Typed id when this entry is a chunk list (M-14).
    pub fn chunk_list_id(&self) -> Option<ChunkListId> {
        matches!(self.kind, TreeEntryKind::ChunkList).then(|| ChunkListId::from_object(self.id))
    }
}

pub const MAX_COMPONENT_BYTES: usize = 255;

fn validate_entry_name(name: &str) -> Result<(), DomainError> {
    if name.is_empty()
        || name.len() > MAX_COMPONENT_BYTES
        || name == "."
        || name == ".."
        || name.contains('/')
        || name.contains('\\')
        || name.contains('\0')
        || name.contains(':')
        || name.chars().any(|ch| (ch as u32) < 0x20)
        || name.ends_with(' ')
        || name.ends_with('.')
        || name.starts_with(".metro")
        || is_windows_reserved(name)
    {
        return Err(DomainError::InvalidTreeEntryName);
    }
    Ok(())
}

/// Windows device names are reserved even with an extension (`CON.txt`).
fn is_windows_reserved(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Validate one path component for use in a tree or index path.
pub fn validate_component(name: &str) -> Result<(), DomainError> {
    validate_entry_name(name)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tree {
    entries: Vec<TreeEntry>,
}

impl Tree {
    pub fn new(entries: Vec<TreeEntry>) -> Result<Self, DomainError> {
        if entries.len() > MAX_TREE_ENTRIES {
            return Err(DomainError::TooManyTreeEntries(entries.len()));
        }
        for pair in entries.windows(2) {
            match pair[0].name.as_bytes().cmp(pair[1].name.as_bytes()) {
                Ordering::Less => {}
                Ordering::Equal => return Err(DomainError::DuplicateTreeEntry),
                Ordering::Greater => return Err(DomainError::TreeNotSorted),
            }
        }
        Ok(Self { entries })
    }

    pub fn entries(&self) -> &[TreeEntry] {
        &self.entries
    }

    pub fn into_entries(self) -> Vec<TreeEntry> {
        self.entries
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: String,
    pub email: String,
    pub timestamp_ns: i64,
    pub tz_offset_min: i32,
}

impl Identity {
    pub fn new(
        name: impl Into<String>,
        email: impl Into<String>,
        timestamp_ns: i64,
        tz_offset_min: i32,
    ) -> Self {
        Self {
            name: name.into(),
            email: email.into(),
            timestamp_ns,
            tz_offset_min,
        }
    }
}

/// Wire-level identity rules: no NUL in strings, no timestamp before 1970.
fn validate_identity(identity: &Identity) -> Result<(), DomainError> {
    if identity.timestamp_ns < 0 {
        return Err(DomainError::InvalidTimestamp(identity.timestamp_ns));
    }
    if identity.name.contains('\0') || identity.email.contains('\0') {
        return Err(DomainError::NulInString);
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitSignature {
    algorithm: u8,
    bytes: Vec<u8>,
}

impl CommitSignature {
    /// Ed25519 signatures are always 64 bytes.
    pub fn ed25519(bytes: [u8; 64]) -> Self {
        Self {
            algorithm: 1,
            bytes: bytes.to_vec(),
        }
    }

    pub fn new(algorithm: u8, bytes: Vec<u8>) -> Result<Self, DomainError> {
        match algorithm {
            1 if bytes.len() == 64 => Ok(Self { algorithm, bytes }),
            1 => Err(DomainError::InvalidSignatureLength(bytes.len())),
            other => Err(DomainError::UnsupportedSignatureAlgorithm(other)),
        }
    }

    pub fn algorithm(&self) -> u8 {
        self.algorithm
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Commit {
    parents: Vec<ObjectId>,
    tree: ObjectId,
    author: Identity,
    committer: Identity,
    message: String,
    line_id: LineId,
    signature: Option<CommitSignature>,
}

impl Commit {
    pub fn new(
        parents: Vec<ObjectId>,
        tree: ObjectId,
        author: Identity,
        committer: Identity,
        message: impl Into<String>,
        line_id: LineId,
    ) -> Result<Self, DomainError> {
        if parents.len() > MAX_PARENTS {
            return Err(DomainError::TooManyParents(parents.len()));
        }
        let message = message.into();
        if message.len() > MAX_MESSAGE_BYTES {
            return Err(DomainError::MessageTooLong(message.len()));
        }
        if message.contains('\0') {
            return Err(DomainError::NulInString);
        }
        validate_identity(&author)?;
        validate_identity(&committer)?;
        Ok(Self {
            parents,
            tree,
            author,
            committer,
            message,
            line_id,
            signature: None,
        })
    }

    /// Attach a signature (commit v2). Rejects an empty or invalid signature.
    pub fn with_signature(mut self, signature: CommitSignature) -> Result<Self, DomainError> {
        let checked = CommitSignature::new(signature.algorithm, signature.bytes)?;
        self.signature = Some(checked);
        Ok(self)
    }

    pub fn signature(&self) -> Option<&CommitSignature> {
        self.signature.as_ref()
    }

    pub fn parents(&self) -> &[ObjectId] {
        &self.parents
    }

    /// Typed parent ids (M-14).
    pub fn parent_ids(&self) -> impl Iterator<Item = CommitId> + '_ {
        self.parents.iter().copied().map(CommitId::from_object)
    }

    /// Typed tree id (M-14).
    pub fn tree_id(&self) -> TreeId {
        TreeId::from_object(self.tree)
    }

    pub fn tree(&self) -> ObjectId {
        self.tree
    }

    pub fn author(&self) -> &Identity {
        &self.author
    }

    pub fn committer(&self) -> &Identity {
        &self.committer
    }

    pub fn message(&self) -> &str {
        &self.message
    }

    pub fn line_id(&self) -> LineId {
        self.line_id
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Blob {
    bytes: Vec<u8>,
}

impl Blob {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

pub const MAX_CHUNKS: usize = 1_000_000;
pub const CHUNK_MIN_BYTES: usize = 64 * 1024;
pub const CHUNK_AVG_BYTES: usize = 256 * 1024;
pub const CHUNK_MAX_BYTES: usize = 1024 * 1024;
/// Files at or above this size are stored as a chunk list.
pub const CHUNK_THRESHOLD_BYTES: u64 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChunkRef {
    pub id: ObjectId,
    pub len: u64,
}

impl ChunkRef {
    /// Chunks are blob objects (M-14).
    pub fn blob_id(self) -> BlobId {
        BlobId::from_object(self.id)
    }
}

/// A large file split into content-defined chunks (blob objects).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChunkList {
    chunks: Vec<ChunkRef>,
}

impl ChunkList {
    pub fn new(chunks: Vec<ChunkRef>) -> Result<Self, DomainError> {
        if chunks.is_empty() || chunks.len() > MAX_CHUNKS {
            return Err(DomainError::InvalidChunkList);
        }
        for chunk in &chunks {
            if chunk.len == 0 || chunk.len > CHUNK_MAX_BYTES as u64 {
                return Err(DomainError::InvalidChunkList);
            }
        }
        Ok(Self { chunks })
    }

    pub fn chunks(&self) -> &[ChunkRef] {
        &self.chunks
    }

    pub fn total_len(&self) -> u64 {
        self.chunks.iter().map(|chunk| chunk.len).sum()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
// Commits carry identities, a message and optionally a 64-byte signature, so
// they dominate the enum size. Boxing them would add an allocation to every
// commit read/write for no runtime benefit.
#[allow(clippy::large_enum_variant)]
pub enum Object {
    Commit(Commit),
    Tree(Tree),
    Blob(Blob),
    ChunkList(ChunkList),
}

impl Object {
    pub const fn object_type(&self) -> ObjectType {
        match self {
            Self::Commit(_) => ObjectType::Commit,
            Self::Tree(_) => ObjectType::Tree,
            Self::Blob(_) => ObjectType::Blob,
            Self::ChunkList(_) => ObjectType::ChunkList,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DomainError {
    UnsupportedObjectType(u8),
    UnsupportedTreeEntryKind(u8),
    InvalidFileMode(u32),
    InvalidTreeEntryMode,
    InvalidTreeEntryName,
    TreeNotSorted,
    DuplicateTreeEntry,
    TooManyTreeEntries(usize),
    TooManyParents(usize),
    MessageTooLong(usize),
    InvalidTimestamp(i64),
    NulInString,
    InvalidChunkList,
    InvalidObjectIdHex,
    InvalidLineIdHex,
    UnsupportedSignatureAlgorithm(u8),
    InvalidSignatureLength(usize),
}

impl fmt::Display for DomainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedObjectType(value) => {
                write!(f, "unsupported object type: {value}")
            }
            Self::UnsupportedTreeEntryKind(value) => {
                write!(f, "unsupported tree entry kind: {value}")
            }
            Self::InvalidFileMode(value) => write!(f, "invalid file mode: {value:o}"),
            Self::InvalidTreeEntryMode => f.write_str("invalid tree entry mode"),
            Self::InvalidTreeEntryName => f.write_str("invalid tree entry name"),
            Self::TreeNotSorted => f.write_str("tree entries are not sorted"),
            Self::DuplicateTreeEntry => f.write_str("duplicate tree entry"),
            Self::TooManyTreeEntries(value) => {
                write!(f, "too many tree entries: {value}")
            }
            Self::TooManyParents(value) => write!(f, "too many parents: {value}"),
            Self::MessageTooLong(value) => write!(f, "message too long: {value} bytes"),
            Self::InvalidTimestamp(value) => write!(f, "invalid timestamp: {value}"),
            Self::NulInString => f.write_str("string contains NUL"),
            Self::InvalidChunkList => f.write_str("invalid chunk list"),
            Self::InvalidObjectIdHex => f.write_str("invalid object id hex"),
            Self::InvalidLineIdHex => f.write_str("invalid line id hex"),
            Self::UnsupportedSignatureAlgorithm(value) => {
                write!(f, "unsupported signature algorithm: {value}")
            }
            Self::InvalidSignatureLength(value) => {
                write!(f, "invalid signature length: {value}")
            }
        }
    }
}

impl std::error::Error for DomainError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn object_id_hex_roundtrip() {
        let id = ObjectId::from_hex(
            "b3:f468ac73e3dcf41feaf7ee1a0e1836f91acf0178cbed88830997a46b86966646",
        )
        .unwrap();
        assert_eq!(
            id.to_hex(),
            "f468ac73e3dcf41feaf7ee1a0e1836f91acf0178cbed88830997a46b86966646"
        );
        assert_eq!(id, ObjectId::from_hex(&id.to_hex()).unwrap());
    }

    #[test]
    fn typed_ids_mark_commit_tree_blob_and_chunks() {
        let raw = ObjectId::from_bytes([5; 32]);
        assert_eq!(CommitId::from_object(raw).as_object(), raw);
        assert_eq!(ObjectId::from(BlobId::from_object(raw)), raw);
        assert_eq!(CommitId::from_object(raw).to_string(), raw.to_string());

        let tree = TreeId::from_object(raw);
        let identity = Identity::new("A", "a@example.com", 0, 0);
        let commit = Commit::new(
            vec![raw],
            tree.as_object(),
            identity.clone(),
            identity,
            "m",
            LineId::ZERO,
        )
        .unwrap();
        assert_eq!(commit.tree_id(), tree);
        assert_eq!(
            commit.parent_ids().collect::<Vec<_>>(),
            vec![CommitId::from_object(raw)]
        );

        let entry = TreeEntry::new("a", FileMode::Regular, TreeEntryKind::Blob, raw).unwrap();
        assert_eq!(entry.blob_id(), Some(BlobId::from_object(raw)));
        assert_eq!(entry.tree_id(), None);

        let chunk = ChunkRef { id: raw, len: 3 };
        assert_eq!(chunk.blob_id(), BlobId::from_object(raw));
    }

    #[test]
    fn tree_rejects_unsorted_and_duplicate_names() {
        let id = ObjectId::ZERO;
        let a = TreeEntry::new("a", FileMode::Regular, TreeEntryKind::Blob, id).unwrap();
        let b = TreeEntry::new("b", FileMode::Regular, TreeEntryKind::Blob, id).unwrap();
        assert!(Tree::new(vec![a.clone(), b.clone()]).is_ok());
        assert_eq!(
            Tree::new(vec![b.clone(), a.clone()]).unwrap_err(),
            DomainError::TreeNotSorted
        );
        assert_eq!(
            Tree::new(vec![a.clone(), a]).unwrap_err(),
            DomainError::DuplicateTreeEntry
        );
    }

    #[test]
    fn commit_rejects_negative_timestamp_and_nul() {
        let identity = Identity::new("Test", "test@example.com", 0, 0);
        let commit = |author: Identity, committer: Identity, message: &str| {
            Commit::new(
                vec![],
                ObjectId::ZERO,
                author,
                committer,
                message,
                LineId::ZERO,
            )
        };
        assert_eq!(
            commit(
                Identity::new("Test", "test@example.com", -1, 0),
                identity.clone(),
                "message"
            )
            .unwrap_err(),
            DomainError::InvalidTimestamp(-1)
        );
        assert_eq!(
            commit(identity.clone(), identity.clone(), "a\0b").unwrap_err(),
            DomainError::NulInString
        );
        assert_eq!(
            commit(
                Identity::new("Te\0st", "test@example.com", 0, 0),
                identity.clone(),
                "message"
            )
            .unwrap_err(),
            DomainError::NulInString
        );
    }

    #[test]
    fn mount_requires_directory_mode() {
        let id = ObjectId::ZERO;
        assert!(TreeEntry::new("sub", FileMode::Directory, TreeEntryKind::Mount, id).is_ok());
        assert_eq!(
            TreeEntry::new("sub", FileMode::Regular, TreeEntryKind::Mount, id).unwrap_err(),
            DomainError::InvalidTreeEntryMode
        );
    }

    #[test]
    fn tree_entry_name_validation() {
        let id = ObjectId::ZERO;
        for name in ["", ".", "..", "a/b", "a\\b", ".metro", ".metro-x"] {
            assert_eq!(
                TreeEntry::new(name, FileMode::Regular, TreeEntryKind::Blob, id).unwrap_err(),
                DomainError::InvalidTreeEntryName
            );
        }
        assert!(TreeEntry::new("a", FileMode::Regular, TreeEntryKind::Blob, id).is_ok());
    }

    #[test]
    fn rejects_windows_unsafe_names() {
        let id = ObjectId::ZERO;
        for name in [
            "CON", "con.txt", "NUL", "COM1.log", "a:b", "trail.", "trail ",
        ] {
            assert_eq!(
                TreeEntry::new(name, FileMode::Regular, TreeEntryKind::Blob, id).unwrap_err(),
                DomainError::InvalidTreeEntryName,
                "{name} should be rejected"
            );
        }
        assert!(TreeEntry::new("console.txt", FileMode::Regular, TreeEntryKind::Blob, id).is_ok());
    }
}
