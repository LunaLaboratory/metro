#![forbid(unsafe_code)]

//! metro v0.1 wire format.
//!
//! This crate is the only implementation of the object encoding described in
//! `docs/FORMAT.md`. It does not touch the filesystem or compress payloads.

use metro_domain::{
    Blob, ChunkList, ChunkRef, Commit, CommitSignature, DomainError, FileMode, Identity, LineId,
    Object, ObjectId, ObjectType, Tree, TreeEntry, TreeEntryKind, MAX_CHUNKS, MAX_TREE_ENTRIES,
};

pub const MAGIC: &[u8; 9] = b"METROOBJ\0";
pub const FORMAT_VERSION: u8 = 1;
/// Trees that contain a `Mount` entry are written with version 2.
pub const TREE_FORMAT_VERSION: u8 = 2;
/// Signed commits are written with version 2 (`docs/V0.2.5-SIGNING.md` §4).
pub const COMMIT_FORMAT_VERSION: u8 = 2;
pub const HEADER_LEN: usize = 9 + 1 + 1 + 4;
pub const DEFAULT_MAX_OBJECT_SIZE: u32 = 1024 * 1024 * 1024;
pub const MAX_STRING_BYTES: u32 = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ObjectHeader {
    pub object_type: ObjectType,
    pub version: u8,
    pub payload_len: u32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FormatError {
    TooShort {
        need: usize,
        got: usize,
    },
    BadMagic,
    UnsupportedObjectType(u8),
    UnsupportedVersion(u8),
    PayloadTooLarge {
        len: usize,
        max: usize,
    },
    LengthMismatch {
        expected: usize,
        actual: usize,
    },
    InvalidUtf8,
    StringTooLong {
        len: u32,
        max: u32,
    },
    TrailingBytes {
        remaining: usize,
    },
    HashMismatch {
        expected: ObjectId,
        actual: ObjectId,
    },
    Domain(DomainError),
}

impl From<DomainError> for FormatError {
    fn from(value: DomainError) -> Self {
        Self::Domain(value)
    }
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooShort { need, got } => write!(f, "too short: need {need}, got {got}"),
            Self::BadMagic => f.write_str("bad object magic"),
            Self::UnsupportedObjectType(value) => write!(f, "unsupported object type: {value}"),
            Self::UnsupportedVersion(value) => write!(f, "unsupported object version: {value}"),
            Self::PayloadTooLarge { len, max } => {
                write!(f, "payload too large: {len} > {max}")
            }
            Self::LengthMismatch { expected, actual } => {
                write!(f, "length mismatch: expected {expected}, got {actual}")
            }
            Self::InvalidUtf8 => f.write_str("invalid UTF-8"),
            Self::StringTooLong { len, max } => {
                write!(f, "string too long: {len} > {max}")
            }
            Self::TrailingBytes { remaining } => write!(f, "trailing bytes: {remaining}"),
            Self::HashMismatch { expected, actual } => {
                write!(f, "hash mismatch: expected {expected}, got {actual}")
            }
            Self::Domain(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for FormatError {}

/// BLAKE3-256 over the uncompressed object header + payload.
pub fn object_id(bytes: &[u8]) -> ObjectId {
    ObjectId::from_bytes(*blake3::hash(bytes).as_bytes())
}

pub fn verify_object_id(expected: ObjectId, bytes: &[u8]) -> Result<(), FormatError> {
    let actual = object_id(bytes);
    if actual == expected {
        Ok(())
    } else {
        Err(FormatError::HashMismatch { expected, actual })
    }
}

/// Hash a blob of known length from a reader without buffering the whole file.
pub fn hash_blob_stream<R: std::io::Read>(
    reader: &mut R,
    payload_len: u32,
) -> std::io::Result<ObjectId> {
    let mut hasher = blake3::Hasher::new();
    hasher.update(MAGIC);
    hasher.update(&[ObjectType::Blob.as_u8(), FORMAT_VERSION]);
    hasher.update(&payload_len.to_le_bytes());
    let mut buffer = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let read = reader.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        total += read as u64;
        hasher.update(&buffer[..read]);
    }
    if total != u64::from(payload_len) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "file size changed while hashing",
        ));
    }
    Ok(ObjectId::from_bytes(*hasher.finalize().as_bytes()))
}

pub fn encode_object(object: &Object) -> Result<Vec<u8>, FormatError> {
    let version = match object {
        Object::Tree(tree)
            if tree.entries().iter().any(|entry| {
                entry.kind == TreeEntryKind::Mount || entry.kind == TreeEntryKind::ChunkList
            }) =>
        {
            TREE_FORMAT_VERSION
        }
        Object::ChunkList(_) => TREE_FORMAT_VERSION,
        Object::Commit(commit) if commit.signature().is_some() => COMMIT_FORMAT_VERSION,
        _ => FORMAT_VERSION,
    };
    let payload = encode_payload(object, version);
    let payload_len = u32::try_from(payload.len()).map_err(|_| FormatError::PayloadTooLarge {
        len: payload.len(),
        max: u32::MAX as usize,
    })?;
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.extend_from_slice(MAGIC);
    out.push(object.object_type().as_u8());
    out.push(version);
    out.extend_from_slice(&payload_len.to_le_bytes());
    out.extend_from_slice(&payload);
    Ok(out)
}

pub fn decode_header(bytes: &[u8], max_object_size: u32) -> Result<ObjectHeader, FormatError> {
    if bytes.len() < HEADER_LEN {
        return Err(FormatError::TooShort {
            need: HEADER_LEN,
            got: bytes.len(),
        });
    }
    if &bytes[..MAGIC.len()] != MAGIC {
        return Err(FormatError::BadMagic);
    }
    let type_byte = bytes[MAGIC.len()];
    let object_type = ObjectType::from_u8(type_byte)
        .map_err(|_| FormatError::UnsupportedObjectType(type_byte))?;
    let version = bytes[MAGIC.len() + 1];
    let supported = match object_type {
        ObjectType::Tree => version == FORMAT_VERSION || version == TREE_FORMAT_VERSION,
        ObjectType::ChunkList => version == TREE_FORMAT_VERSION,
        ObjectType::Commit => version == FORMAT_VERSION || version == COMMIT_FORMAT_VERSION,
        _ => version == FORMAT_VERSION,
    };
    if !supported {
        return Err(FormatError::UnsupportedVersion(version));
    }
    let payload_len = u32::from_le_bytes([
        bytes[MAGIC.len() + 2],
        bytes[MAGIC.len() + 3],
        bytes[MAGIC.len() + 4],
        bytes[MAGIC.len() + 5],
    ]);
    if payload_len > max_object_size {
        return Err(FormatError::PayloadTooLarge {
            len: payload_len as usize,
            max: max_object_size as usize,
        });
    }
    Ok(ObjectHeader {
        object_type,
        version,
        payload_len,
    })
}

pub fn decode_object(bytes: &[u8], max_object_size: u32) -> Result<Object, FormatError> {
    let header = decode_header(bytes, max_object_size)?;
    let expected = HEADER_LEN + header.payload_len as usize;
    if bytes.len() != expected {
        return Err(FormatError::LengthMismatch {
            expected,
            actual: bytes.len(),
        });
    }
    let payload = &bytes[HEADER_LEN..];
    decode_payload(header.object_type, header.version, payload)
}

fn encode_commit_body(writer: &mut Writer, commit: &Commit) {
    writer.put_u32(commit.parents().len() as u32);
    for parent in commit.parents() {
        writer.put_object_id(*parent);
    }
    writer.put_object_id(commit.tree());
    writer.put_identity(commit.author());
    writer.put_identity(commit.committer());
    writer.put_string(commit.message());
    writer.put_line_id(commit.line_id());
}

/// Bytes covered by a commit signature: the unsigned commit v2 payload.
///
/// The signature is over `metro-sign`'s domain prefix followed by these bytes
/// (see `docs/V0.2.5-SIGNING.md` §4). The algorithm and length fields are not
/// covered; the object id still hashes the complete encoded object.
pub fn commit_signing_payload(commit: &Commit) -> Vec<u8> {
    let mut writer = Writer::default();
    encode_commit_body(&mut writer, commit);
    writer.into_inner()
}

fn encode_payload(object: &Object, version: u8) -> Vec<u8> {
    let mut writer = Writer::default();
    match object {
        Object::Commit(commit) => {
            encode_commit_body(&mut writer, commit);
            if version >= COMMIT_FORMAT_VERSION {
                if let Some(signature) = commit.signature() {
                    writer.put_u8(signature.algorithm());
                    writer.put_u16(signature.bytes().len() as u16);
                    writer.put_bytes(signature.bytes());
                }
            }
        }
        Object::Tree(tree) => {
            writer.put_u32(tree.entries().len() as u32);
            for entry in tree.entries() {
                writer.put_string(&entry.name);
                writer.put_u32(entry.mode.as_u32());
                writer.put_u8(entry.kind.as_u8());
                writer.put_object_id(entry.id);
            }
        }
        Object::Blob(blob) => writer.put_bytes(blob.bytes()),
        Object::ChunkList(list) => {
            writer.put_u32(list.chunks().len() as u32);
            for chunk in list.chunks() {
                writer.put_object_id(chunk.id);
                writer.put_u64(chunk.len);
            }
        }
    }
    writer.into_inner()
}

fn decode_payload(
    object_type: ObjectType,
    version: u8,
    payload: &[u8],
) -> Result<Object, FormatError> {
    let mut reader = Reader::new(payload);
    let object = match object_type {
        ObjectType::Commit => {
            let parent_count = reader.read_u32()? as usize;
            if parent_count > metro_domain::MAX_PARENTS {
                return Err(FormatError::Domain(DomainError::TooManyParents(
                    parent_count,
                )));
            }
            let mut parents = Vec::with_capacity(parent_count);
            for _ in 0..parent_count {
                parents.push(reader.read_object_id()?);
            }
            let tree = reader.read_object_id()?;
            let author = reader.read_identity()?;
            let committer = reader.read_identity()?;
            let message = reader.read_string()?;
            let line_id = reader.read_line_id()?;
            let mut commit = Commit::new(parents, tree, author, committer, message, line_id)?;
            if version >= COMMIT_FORMAT_VERSION {
                let algorithm = reader.read_u8()?;
                let signature_len = reader.read_u16()? as usize;
                let signature = reader.read_bytes(signature_len)?.to_vec();
                commit = commit.with_signature(CommitSignature::new(algorithm, signature)?)?;
            }
            Object::Commit(commit)
        }
        ObjectType::Tree => {
            let entry_count = reader.read_u32()? as usize;
            if entry_count > MAX_TREE_ENTRIES {
                return Err(FormatError::Domain(DomainError::TooManyTreeEntries(
                    entry_count,
                )));
            }
            // Each entry needs at least 42 bytes (name len + 1 name byte + mode +
            // kind + id). Reject impossible counts before allocating.
            const MIN_TREE_ENTRY_BYTES: usize = 4 + 1 + 4 + 1 + 32;
            let needed = entry_count.saturating_mul(MIN_TREE_ENTRY_BYTES);
            if needed > reader.remaining() {
                return Err(FormatError::TooShort {
                    need: needed,
                    got: reader.remaining(),
                });
            }
            let mut entries = Vec::with_capacity(entry_count);
            for _ in 0..entry_count {
                let name = reader.read_string()?;
                let mode = FileMode::from_u32(reader.read_u32()?)?;
                let kind = TreeEntryKind::from_u8(reader.read_u8()?)?;
                if version < TREE_FORMAT_VERSION
                    && matches!(kind, TreeEntryKind::Mount | TreeEntryKind::ChunkList)
                {
                    return Err(FormatError::Domain(DomainError::UnsupportedTreeEntryKind(
                        kind.as_u8(),
                    )));
                }
                let id = reader.read_object_id()?;
                entries.push(TreeEntry::new(name, mode, kind, id)?);
            }
            Object::Tree(Tree::new(entries)?)
        }
        ObjectType::ChunkList => {
            let count = reader.read_u32()? as usize;
            if count == 0 || count > MAX_CHUNKS {
                return Err(FormatError::Domain(DomainError::InvalidChunkList));
            }
            const MIN_CHUNK_ENTRY: usize = 32 + 8;
            let needed = count.saturating_mul(MIN_CHUNK_ENTRY);
            if needed > reader.remaining() {
                return Err(FormatError::TooShort {
                    need: needed,
                    got: reader.remaining(),
                });
            }
            let mut chunks = Vec::with_capacity(count);
            for _ in 0..count {
                let id = reader.read_object_id()?;
                let len = reader.read_u64()?;
                chunks.push(ChunkRef { id, len });
            }
            Object::ChunkList(ChunkList::new(chunks)?)
        }
        ObjectType::Blob => {
            let bytes = reader.read_bytes(payload.len())?;
            Object::Blob(Blob::new(bytes.to_vec()))
        }
    };
    reader.finish()?;
    Ok(object)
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

    fn put_u8(&mut self, value: u8) {
        self.bytes.push(value);
    }

    fn put_u32(&mut self, value: u32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u16(&mut self, value: u16) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_i32(&mut self, value: i32) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_i64(&mut self, value: i64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_u64(&mut self, value: u64) {
        self.bytes.extend_from_slice(&value.to_le_bytes());
    }

    fn put_string(&mut self, value: &str) {
        let bytes = value.as_bytes();
        self.put_u32(bytes.len() as u32);
        self.put_bytes(bytes);
    }

    fn put_object_id(&mut self, id: ObjectId) {
        self.put_bytes(id.as_bytes());
    }

    fn put_line_id(&mut self, id: LineId) {
        self.put_bytes(id.as_bytes());
    }

    fn put_identity(&mut self, identity: &Identity) {
        self.put_string(&identity.name);
        self.put_string(&identity.email);
        self.put_i64(identity.timestamp_ns);
        self.put_i32(identity.tz_offset_min);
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

    fn finish(&self) -> Result<(), FormatError> {
        if self.position == self.bytes.len() {
            Ok(())
        } else {
            Err(FormatError::TrailingBytes {
                remaining: self.bytes.len() - self.position,
            })
        }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], FormatError> {
        let end = self
            .position
            .checked_add(len)
            .ok_or(FormatError::TooShort {
                need: usize::MAX,
                got: self.bytes.len(),
            })?;
        if end > self.bytes.len() {
            return Err(FormatError::TooShort {
                need: end,
                got: self.bytes.len(),
            });
        }
        let slice = &self.bytes[self.position..end];
        self.position = end;
        Ok(slice)
    }

    fn read_u8(&mut self) -> Result<u8, FormatError> {
        Ok(self.read_bytes(1)?[0])
    }

    fn read_u32(&mut self) -> Result<u32, FormatError> {
        let bytes = self.read_bytes(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_u16(&mut self) -> Result<u16, FormatError> {
        let bytes = self.read_bytes(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn read_i32(&mut self) -> Result<i32, FormatError> {
        let bytes = self.read_bytes(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn read_i64(&mut self) -> Result<i64, FormatError> {
        let bytes = self.read_bytes(8)?;
        Ok(i64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_u64(&mut self) -> Result<u64, FormatError> {
        let bytes = self.read_bytes(8)?;
        Ok(u64::from_le_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ]))
    }

    fn read_string(&mut self) -> Result<String, FormatError> {
        let len = self.read_u32()?;
        if len > MAX_STRING_BYTES {
            return Err(FormatError::StringTooLong {
                len,
                max: MAX_STRING_BYTES,
            });
        }
        let bytes = self.read_bytes(len as usize)?;
        let value = std::str::from_utf8(bytes).map_err(|_| FormatError::InvalidUtf8)?;
        if value.contains('\0') {
            return Err(FormatError::Domain(DomainError::NulInString));
        }
        Ok(value.to_owned())
    }

    fn read_object_id(&mut self) -> Result<ObjectId, FormatError> {
        let bytes = self.read_bytes(metro_domain::OBJECT_ID_LEN)?;
        let mut id = [0u8; metro_domain::OBJECT_ID_LEN];
        id.copy_from_slice(bytes);
        Ok(ObjectId::from_bytes(id))
    }

    fn read_line_id(&mut self) -> Result<LineId, FormatError> {
        let bytes = self.read_bytes(metro_domain::LINE_ID_LEN)?;
        let mut id = [0u8; metro_domain::LINE_ID_LEN];
        id.copy_from_slice(bytes);
        Ok(LineId::from_bytes(id))
    }

    fn read_identity(&mut self) -> Result<Identity, FormatError> {
        Ok(Identity::new(
            self.read_string()?,
            self.read_string()?,
            self.read_i64()?,
            self.read_i32()?,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use metro_domain::{FileMode, LineId, TreeEntryKind};

    const EMPTY_BLOB_ID: &str =
        "b3:f468ac73e3dcf41feaf7ee1a0e1836f91acf0178cbed88830997a46b86966646";
    const EMPTY_BLOB_RAW: &str = "4d4554524f4f424a00030100000000";
    const HELLO_BLOB_ID: &str =
        "b3:5ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc";
    const HELLO_BLOB_RAW: &str = "4d4554524f4f424a0003010600000068656c6c6f0a";
    const TREE_ID: &str = "b3:e3559d2789346e3fd0809d4c747c331d40139d6b2d9b11edaa0178e1127a7bb2";
    const TREE_RAW: &str = "4d4554524f4f424a00020136000000010000000900000068656c6c6f2e747874a4810000015ae6d1eaee2a8bd0355e74dcf46cedf08f4d0cb12f1e034f1b77bf35931f4bdc";
    const COMMIT_ID: &str = "b3:17b3ecc52d6e4dd2aebe1c63277a96fd634fbdcf6d11ae63008abfaa73f4c0d6";
    const COMMIT_RAW: &str = "4d4554524f4f424a0001018d00000000000000e3559d2789346e3fd0809d4c747c331d40139d6b2d9b11edaa0178e1127a7bb204000000546573741000000074657374406578616d706c652e636f6d00000000000000000000000004000000546573741000000074657374406578616d706c652e636f6d00000000000000000000000005000000746573740a00000000000000000000000000000000";

    fn hex(bytes: &[u8]) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut out = String::with_capacity(bytes.len() * 2);
        for byte in bytes {
            out.push(HEX[(byte >> 4) as usize] as char);
            out.push(HEX[(byte & 0x0f) as usize] as char);
        }
        out
    }

    fn empty_blob() -> Object {
        Object::Blob(Blob::new(Vec::new()))
    }

    fn hello_blob() -> Object {
        Object::Blob(Blob::new(b"hello\n".to_vec()))
    }

    fn hello_tree() -> Object {
        let entry = TreeEntry::new(
            "hello.txt",
            FileMode::Regular,
            TreeEntryKind::Blob,
            ObjectId::from_hex(HELLO_BLOB_ID).unwrap(),
        )
        .unwrap();
        Object::Tree(Tree::new(vec![entry]).unwrap())
    }

    fn test_commit() -> Object {
        let identity = Identity::new("Test", "test@example.com", 0, 0);
        Object::Commit(
            Commit::new(
                Vec::new(),
                ObjectId::from_hex(TREE_ID).unwrap(),
                identity.clone(),
                identity,
                "test\n",
                LineId::ZERO,
            )
            .unwrap(),
        )
    }

    #[test]
    fn empty_blob_vector() {
        let raw = encode_object(&empty_blob()).unwrap();
        assert_eq!(hex(&raw), EMPTY_BLOB_RAW);
        assert_eq!(object_id(&raw), ObjectId::from_hex(EMPTY_BLOB_ID).unwrap());
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap(),
            empty_blob()
        );
    }

    #[test]
    fn hello_blob_vector() {
        let raw = encode_object(&hello_blob()).unwrap();
        assert_eq!(hex(&raw), HELLO_BLOB_RAW);
        assert_eq!(object_id(&raw), ObjectId::from_hex(HELLO_BLOB_ID).unwrap());
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap(),
            hello_blob()
        );
    }

    #[test]
    fn tree_vector() {
        let raw = encode_object(&hello_tree()).unwrap();
        assert_eq!(hex(&raw), TREE_RAW);
        assert_eq!(object_id(&raw), ObjectId::from_hex(TREE_ID).unwrap());
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap(),
            hello_tree()
        );
    }

    #[test]
    fn commit_vector() {
        let raw = encode_object(&test_commit()).unwrap();
        assert_eq!(hex(&raw), COMMIT_RAW);
        assert_eq!(object_id(&raw), ObjectId::from_hex(COMMIT_ID).unwrap());
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap(),
            test_commit()
        );
    }

    fn signed_commit() -> Object {
        let Object::Commit(commit) = test_commit() else {
            unreachable!()
        };
        let signed = commit
            .with_signature(CommitSignature::ed25519([7u8; 64]))
            .unwrap();
        Object::Commit(signed)
    }

    #[test]
    fn signed_commit_roundtrips_as_version_2() {
        let raw = encode_object(&signed_commit()).unwrap();
        assert_eq!(raw[MAGIC.len() + 1], COMMIT_FORMAT_VERSION);
        assert_ne!(raw, encode_object(&test_commit()).unwrap());
        let decoded = decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap();
        assert_eq!(decoded, signed_commit());
        let Object::Commit(commit) = decoded else {
            unreachable!()
        };
        assert_eq!(commit.signature().unwrap().algorithm(), 1);
        assert_eq!(commit.signature().unwrap().bytes(), &[7u8; 64]);
    }

    #[test]
    fn v1_commit_decodes_without_a_signature() {
        let raw = encode_object(&test_commit()).unwrap();
        assert_eq!(raw[MAGIC.len() + 1], FORMAT_VERSION);
        let Object::Commit(commit) = decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap() else {
            unreachable!()
        };
        assert!(commit.signature().is_none());
    }

    #[test]
    fn signing_payload_covers_the_body_but_not_the_signature() {
        let Object::Commit(commit) = test_commit() else {
            unreachable!()
        };
        let body = commit_signing_payload(&commit);
        let signed = commit
            .with_signature(CommitSignature::ed25519([9u8; 64]))
            .unwrap();
        assert_eq!(commit_signing_payload(&signed), body);
        // The unsigned payload is exactly the v2 payload minus alg/len/sig.
        let raw = encode_object(&Object::Commit(signed)).unwrap();
        let v2_payload = &raw[HEADER_LEN..];
        assert_eq!(&v2_payload[..body.len()], body.as_slice());
        assert_eq!(v2_payload.len(), body.len() + 1 + 2 + 64);
    }

    #[test]
    fn rejects_an_unknown_signature_algorithm() {
        let Object::Commit(commit) = signed_commit() else {
            unreachable!()
        };
        let body = commit_signing_payload(&commit);
        let mut raw = encode_object(&Object::Commit(commit)).unwrap();
        let alg_offset = HEADER_LEN + body.len();
        raw[alg_offset] = 9;
        assert!(matches!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE),
            Err(FormatError::Domain(
                DomainError::UnsupportedSignatureAlgorithm(9)
            ))
        ));
    }

    #[test]
    fn rejects_a_truncated_signature() {
        let Object::Commit(commit) = signed_commit() else {
            unreachable!()
        };
        let body = commit_signing_payload(&commit);
        let mut raw = encode_object(&Object::Commit(commit)).unwrap();
        let len_offset = HEADER_LEN + body.len() + 1;
        raw[len_offset] = 63;
        assert!(matches!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE),
            Err(FormatError::Domain(DomainError::InvalidSignatureLength(63)))
        ));
    }

    #[test]
    fn rejects_bad_magic() {
        let mut raw = encode_object(&empty_blob()).unwrap();
        raw[0] ^= 0xff;
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::BadMagic
        );
    }

    #[test]
    fn rejects_bad_version() {
        let mut raw = encode_object(&empty_blob()).unwrap();
        raw[10] = 2;
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::UnsupportedVersion(2)
        );
    }

    #[test]
    fn rejects_unknown_type() {
        let mut raw = encode_object(&empty_blob()).unwrap();
        raw[9] = 4;
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::UnsupportedObjectType(4)
        );
    }

    #[test]
    fn rejects_truncated_header() {
        let raw = encode_object(&empty_blob()).unwrap();
        let err = decode_object(&raw[..HEADER_LEN - 1], DEFAULT_MAX_OBJECT_SIZE).unwrap_err();
        assert!(matches!(err, FormatError::TooShort { .. }));
    }

    #[test]
    fn rejects_length_mismatch() {
        let mut raw = encode_object(&empty_blob()).unwrap();
        raw.push(0);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::LengthMismatch {
                expected: HEADER_LEN,
                actual: HEADER_LEN + 1
            }
        );
    }

    #[test]
    fn rejects_payload_over_limit_before_payload_decode() {
        let raw = encode_object(&hello_blob()).unwrap();
        assert_eq!(
            decode_object(&raw, 1).unwrap_err(),
            FormatError::PayloadTooLarge { len: 6, max: 1 }
        );
    }

    #[test]
    fn rejects_unknown_tree_kind() {
        let mut writer = Writer::default();
        writer.put_u32(1);
        writer.put_string("a");
        writer.put_u32(FileMode::Regular.as_u32());
        writer.put_u8(3);
        writer.put_object_id(ObjectId::ZERO);
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Tree.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::Domain(DomainError::UnsupportedTreeEntryKind(3))
        );
    }

    #[test]
    fn rejects_unsorted_tree() {
        let a =
            TreeEntry::new("b", FileMode::Regular, TreeEntryKind::Blob, ObjectId::ZERO).unwrap();
        let b =
            TreeEntry::new("a", FileMode::Regular, TreeEntryKind::Blob, ObjectId::ZERO).unwrap();
        // Tree::new rejects this, so construct the payload manually.
        let mut writer = Writer::default();
        writer.put_u32(2);
        for entry in [a, b] {
            writer.put_string(&entry.name);
            writer.put_u32(entry.mode.as_u32());
            writer.put_u8(entry.kind.as_u8());
            writer.put_object_id(entry.id);
        }
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Tree.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::Domain(DomainError::TreeNotSorted)
        );
    }

    #[test]
    fn rejects_invalid_utf8_name() {
        let mut writer = Writer::default();
        writer.put_u32(1);
        writer.put_u32(1);
        writer.put_u8(0xff);
        writer.put_u32(FileMode::Regular.as_u32());
        writer.put_u8(TreeEntryKind::Blob.as_u8());
        writer.put_object_id(ObjectId::ZERO);
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Tree.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::InvalidUtf8
        );
    }

    #[test]
    fn rejects_nul_in_commit_message() {
        let identity = Identity::new("Test", "test@example.com", 0, 0);
        let mut writer = Writer::default();
        writer.put_u32(0);
        writer.put_object_id(ObjectId::ZERO);
        writer.put_identity(&identity);
        writer.put_identity(&identity);
        writer.put_string("bad\0message");
        writer.put_line_id(LineId::ZERO);
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Commit.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::Domain(DomainError::NulInString)
        );
    }

    #[test]
    fn rejects_negative_identity_timestamp() {
        let identity = Identity::new("Test", "test@example.com", -1, 0);
        let mut writer = Writer::default();
        writer.put_u32(0);
        writer.put_object_id(ObjectId::ZERO);
        writer.put_identity(&identity);
        writer.put_identity(&identity);
        writer.put_string("message");
        writer.put_line_id(LineId::ZERO);
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Commit.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::Domain(DomainError::InvalidTimestamp(-1))
        );
    }

    #[test]
    fn rejects_impossible_tree_entry_count_before_allocating() {
        let mut writer = Writer::default();
        writer.put_u32(1_000_000);
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Tree.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert!(matches!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::TooShort { .. }
        ));
    }

    #[test]
    fn tree_v2_roundtrips_mount_entries() {
        let mount = TreeEntry::new(
            "sub",
            FileMode::Directory,
            TreeEntryKind::Mount,
            ObjectId::ZERO,
        )
        .unwrap();
        let tree = Object::Tree(Tree::new(vec![mount]).unwrap());
        let raw = encode_object(&tree).unwrap();
        assert_eq!(raw[MAGIC.len() + 1], TREE_FORMAT_VERSION);
        match decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap() {
            Object::Tree(decoded) => {
                assert_eq!(decoded.entries()[0].kind, TreeEntryKind::Mount);
                assert_eq!(decoded.entries()[0].mode, FileMode::Directory);
            }
            other => panic!("expected tree, got {other:?}"),
        }
    }

    #[test]
    fn tree_v1_rejects_mount_entries() {
        let mut writer = Writer::default();
        writer.put_u32(1);
        writer.put_string("sub");
        writer.put_u32(FileMode::Directory.as_u32());
        writer.put_u8(TreeEntryKind::Mount.as_u8());
        writer.put_object_id(ObjectId::ZERO);
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Tree.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::Domain(DomainError::UnsupportedTreeEntryKind(3))
        );
    }

    #[test]
    fn detects_hash_mismatch() {
        let raw = encode_object(&hello_blob()).unwrap();
        assert_eq!(
            verify_object_id(ObjectId::ZERO, &raw).unwrap_err(),
            FormatError::HashMismatch {
                expected: ObjectId::ZERO,
                actual: object_id(&raw)
            }
        );
    }

    #[test]
    fn rejects_trailing_bytes() {
        let mut writer = Writer::default();
        writer.put_u32(0);
        writer.put_object_id(ObjectId::from_hex(TREE_ID).unwrap());
        writer.put_identity(&Identity::new("Test", "test@example.com", 0, 0));
        writer.put_identity(&Identity::new("Test", "test@example.com", 0, 0));
        writer.put_string("test\n");
        writer.put_line_id(LineId::ZERO);
        writer.put_u8(0);
        let payload = writer.into_inner();
        let mut raw = Vec::new();
        raw.extend_from_slice(MAGIC);
        raw.push(ObjectType::Commit.as_u8());
        raw.push(FORMAT_VERSION);
        raw.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        raw.extend_from_slice(&payload);
        assert_eq!(
            decode_object(&raw, DEFAULT_MAX_OBJECT_SIZE).unwrap_err(),
            FormatError::TrailingBytes { remaining: 1 }
        );
    }
}
