use metro_domain::{
    Blob, ChunkList, ChunkRef, Object, ObjectId, CHUNK_AVG_BYTES, CHUNK_MAX_BYTES, CHUNK_MIN_BYTES,
};
use metro_format::{encode_object, object_id};
use metro_storage::ObjectStore;

use crate::error::CoreError;
use crate::tree::ObjectWriter;

/// Content-defined chunking with a gear hash. The table is derived from the
/// byte value so the boundaries are deterministic across platforms.
fn gear(byte: u8) -> u64 {
    let mut value = u64::from(byte).wrapping_add(0x9e37_79b9_7f4a_7c15);
    value = (value ^ (value >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value = (value ^ (value >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

/// Split `data` into `(offset, length)` ranges.
pub fn split_ranges(data: &[u8]) -> Vec<(usize, usize)> {
    if data.is_empty() {
        return Vec::new();
    }
    let mask = (CHUNK_AVG_BYTES.next_power_of_two() - 1) as u64;
    let mut ranges = Vec::new();
    let mut start = 0;
    let mut hash = 0u64;
    for (index, byte) in data.iter().enumerate() {
        hash = (hash << 1).wrapping_add(gear(*byte));
        let length = index + 1 - start;
        if length >= CHUNK_MIN_BYTES && (hash & mask == 0 || length >= CHUNK_MAX_BYTES) {
            ranges.push((start, length));
            start = index + 1;
            hash = 0;
        }
    }
    if start < data.len() {
        ranges.push((start, data.len() - start));
    }
    ranges
}

/// Chunk `data`, store every chunk plus the chunk list, and return the list id.
pub fn chunk_and_store<W: ObjectWriter + ?Sized>(
    writer: &W,
    data: &[u8],
) -> Result<ObjectId, CoreError> {
    let mut chunks = Vec::new();
    for (offset, length) in split_ranges(data) {
        let blob = Blob::new(data[offset..offset + length].to_vec());
        let id = writer.write_object_deferred(&Object::Blob(blob))?;
        chunks.push(ChunkRef {
            id,
            len: length as u64,
        });
    }
    let list = ChunkList::new(chunks)?;
    writer.write_object_deferred(&Object::ChunkList(list))
}

/// Compute the chunk list id for `data` without writing any object.
pub fn hash_chunked(data: &[u8]) -> Result<ObjectId, CoreError> {
    let mut chunks = Vec::new();
    for (offset, length) in split_ranges(data) {
        let blob = Blob::new(data[offset..offset + length].to_vec());
        let raw = encode_object(&Object::Blob(blob))?;
        chunks.push(ChunkRef {
            id: object_id(&raw),
            len: length as u64,
        });
    }
    let list = ChunkList::new(chunks)?;
    let raw = encode_object(&Object::ChunkList(list))?;
    Ok(object_id(&raw))
}

/// Reassemble a chunk list into the original file bytes.
pub fn assemble(store: &ObjectStore, list: &ChunkList) -> Result<Vec<u8>, CoreError> {
    let mut out = Vec::with_capacity(list.total_len() as usize);
    for chunk in list.chunks() {
        match store.read(chunk.id)? {
            Object::Blob(blob) => {
                if blob.bytes().len() as u64 != chunk.len {
                    return Err(CoreError::Storage(
                        metro_storage::StorageError::CorruptObject(chunk.id),
                    ));
                }
                out.extend_from_slice(blob.bytes());
            }
            _ => {
                return Err(CoreError::Storage(
                    metro_storage::StorageError::CorruptObject(chunk.id),
                ))
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Test writer: `metro-storage` is read-only (V5), so tests use the same
    /// object-write primitive as production.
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

    #[test]
    fn split_is_deterministic_and_bounded() {
        let data: Vec<u8> = (0..3 * 1024 * 1024)
            .map(|index| (index * 31 % 251) as u8)
            .collect();
        let first = split_ranges(&data);
        let second = split_ranges(&data);
        assert_eq!(first, second);
        assert!(first.len() > 1);
        let mut total = 0;
        for (offset, length) in &first {
            assert_eq!(*offset, total);
            assert!(*length > 0 && *length <= CHUNK_MAX_BYTES);
            total += length;
        }
        assert_eq!(total, data.len());
    }

    #[test]
    fn chunks_roundtrip_through_the_store() {
        let dir = std::env::temp_dir().join(format!(
            "metro-chunk-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let store = ObjectStore::new(&dir, 1 << 30);
        let data: Vec<u8> = (0..2 * 1024 * 1024)
            .map(|index| (index * 17 % 253) as u8)
            .collect();
        let id = chunk_and_store(&TestWriter(&store), &data).unwrap();
        assert_eq!(hash_chunked(&data).unwrap(), id);
        let object = store.read(id).unwrap();
        match object {
            Object::ChunkList(list) => assert_eq!(assemble(&store, &list).unwrap(), data),
            other => panic!("expected chunk list, got {other:?}"),
        }
        let _ = std::fs::remove_dir_all(&dir);
    }
}
