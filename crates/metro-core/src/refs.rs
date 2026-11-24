use std::fs;
use std::path::{Path, PathBuf};

use metro_domain::{LineId, ObjectId};
use metro_format::object_id;
use metro_storage::Durability;
use metro_vrw::atomic_write_with;

use crate::error::{ref_conflict, CoreError};

const REF_MAGIC: &[u8; 8] = b"METROREF";
const REF_VERSION: u32 = 1;
const REF_LEN: usize = 8 + 4 + 32 + 8 + 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ref {
    pub head: ObjectId,
    pub generation: u64,
}

impl Ref {
    pub const UNBORN: Self = Self {
        head: ObjectId::ZERO,
        generation: 0,
    };

    pub fn is_unborn(&self) -> bool {
        self.head.is_zero()
    }
}

/// Decode a ref record without touching the filesystem.
pub fn decode_ref(bytes: &[u8]) -> Result<Ref, CoreError> {
    if bytes.len() != REF_LEN {
        return Err(CoreError::CorruptRef(format!(
            "expected {REF_LEN} bytes, got {}",
            bytes.len()
        )));
    }
    if &bytes[..8] != REF_MAGIC {
        return Err(CoreError::CorruptRef("bad magic".to_owned()));
    }
    let version = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
    if version != REF_VERSION {
        return Err(CoreError::CorruptRef(format!(
            "unsupported version: {version}"
        )));
    }
    let mut head = [0u8; 32];
    head.copy_from_slice(&bytes[12..44]);
    let generation = u64::from_le_bytes([
        bytes[44], bytes[45], bytes[46], bytes[47], bytes[48], bytes[49], bytes[50], bytes[51],
    ]);
    let expected_checksum = object_id(&bytes[..52]);
    if expected_checksum.as_bytes() != &bytes[52..84] {
        return Err(CoreError::CorruptRef("checksum mismatch".to_owned()));
    }
    let reference = Ref {
        head: ObjectId::from_bytes(head),
        generation,
    };
    if reference.head.is_zero() && reference.generation != 0 {
        return Err(CoreError::CorruptRef(
            "unborn ref has non-zero generation".to_owned(),
        ));
    }
    Ok(reference)
}

#[derive(Clone, Debug)]
pub struct RefStore {
    path: PathBuf,
    durability: Durability,
}

impl RefStore {
    pub fn new(metro_dir: &Path, line_id: LineId) -> Self {
        Self::with_durability(metro_dir, line_id, Durability::Critical)
    }

    pub fn with_durability(metro_dir: &Path, line_id: LineId, durability: Durability) -> Self {
        let path = metro_dir.join("refs").join("lines").join(line_id.to_hex());
        Self { path, durability }
    }

    /// Open an arbitrary ref file (used for tags).
    pub fn at(path: PathBuf) -> Self {
        Self {
            path,
            durability: Durability::Critical,
        }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn read(&self) -> Result<Option<Ref>, CoreError> {
        let metadata = match fs::metadata(&self.path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        if metadata.len() != REF_LEN as u64 {
            return Err(CoreError::CorruptRef(format!(
                "expected {REF_LEN} bytes, got {}",
                metadata.len()
            )));
        }
        let bytes = fs::read(&self.path)?;
        decode_ref(&bytes).map(Some)
    }

    pub fn update(
        &self,
        expected_generation: u64,
        head: metro_domain::CommitId,
    ) -> Result<Ref, CoreError> {
        let next = self.prepare_update(expected_generation, head)?;
        self.write(self.read()?, next)?;
        Ok(next)
    }

    /// Check the CAS generation and compute the next ref without writing.
    pub fn prepare_update(
        &self,
        expected_generation: u64,
        head: metro_domain::CommitId,
    ) -> Result<Ref, CoreError> {
        let current_opt = self.read()?;
        let current = current_opt.unwrap_or(Ref::UNBORN);
        if current.generation != expected_generation {
            return Err(ref_conflict(expected_generation, current.generation));
        }
        let generation = current
            .generation
            .checked_add(1)
            .ok_or(CoreError::CorruptRef("generation overflow".to_owned()))?;
        Ok(Ref {
            head: head.as_object(),
            generation,
        })
    }

    pub fn write(&self, expected: Option<Ref>, next: Ref) -> Result<(), CoreError> {
        let current = self.read()?;
        match expected {
            None => {
                if current.is_some() {
                    return Err(CoreError::RefExists);
                }
            }
            Some(expected) => match current {
                Some(current) if current.generation == expected.generation => {}
                Some(current) => return Err(ref_conflict(expected.generation, current.generation)),
                None => return Err(ref_conflict(expected.generation, 0)),
            },
        }
        atomic_write_with(&self.path, &encode_ref(next), self.durability)?;
        Ok(())
    }
}

pub fn encode_ref(reference: Ref) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(REF_LEN);
    bytes.extend_from_slice(REF_MAGIC);
    bytes.extend_from_slice(&REF_VERSION.to_le_bytes());
    bytes.extend_from_slice(reference.head.as_bytes());
    bytes.extend_from_slice(&reference.generation.to_le_bytes());
    let checksum = object_id(&bytes);
    bytes.extend_from_slice(checksum.as_bytes());
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};

    static COUNTER: AtomicU64 = AtomicU64::new(0);

    struct TestDir(PathBuf);

    impl TestDir {
        fn new() -> Self {
            let path = std::env::temp_dir().join(format!(
                "metro-ref-test-{}-{}",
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

    fn store(dir: &TestDir) -> RefStore {
        RefStore::new(dir.0.as_path(), LineId::ZERO)
    }

    #[test]
    fn missing_ref_is_unborn() {
        let dir = TestDir::new();
        assert_eq!(store(&dir).read().unwrap(), None);
    }

    #[test]
    fn update_and_read() {
        let dir = TestDir::new();
        let store = store(&dir);
        let head = ObjectId::from_bytes([7; 32]);
        let updated = store.update(0, head.into()).unwrap();
        assert_eq!(updated.head, head);
        assert_eq!(updated.generation, 1);
        assert_eq!(store.read().unwrap(), Some(updated));
    }

    #[test]
    fn stale_generation_conflicts() {
        let dir = TestDir::new();
        let store = store(&dir);
        store
            .update(0, ObjectId::from_bytes([1; 32]).into())
            .unwrap();
        assert!(matches!(
            store.update(0, ObjectId::from_bytes([2; 32]).into()),
            Err(CoreError::RefConflict { .. })
        ));
    }

    #[test]
    fn detects_checksum_corruption() {
        let dir = TestDir::new();
        let store = store(&dir);
        store
            .update(0, ObjectId::from_bytes([1; 32]).into())
            .unwrap();
        let path = store.path();
        let mut bytes = fs::read(path).unwrap();
        bytes[12] ^= 0xff;
        fs::write(path, bytes).unwrap();
        assert!(matches!(
            store.read(),
            Err(CoreError::CorruptRef(message)) if message == "checksum mismatch"
        ));
    }
}
