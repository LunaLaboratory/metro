//! Pure recovery decisions for the `index.next` protocol.
//!
//! The decision function is intentionally separate from filesystem I/O so the
//! state table in `docs/RECOVERY.md` can be tested exhaustively.

use metro_domain::ObjectId;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RefState {
    pub head: ObjectId,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct IndexState {
    pub head: ObjectId,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexRecovery {
    /// Ref and index agree; no pending index.next.
    Nothing,
    /// Ref committed and index.next matches it; apply index.next.
    ApplyNext,
    /// Ref did not commit; discard the pending index.next.
    DiscardNext,
    /// Index is missing or stale; rebuild it from ref.
    RebuildIndex,
    /// Discard a non-matching index.next and rebuild the index from ref.
    DiscardNextAndRebuildIndex,
}

fn matches(left: IndexState, right: RefState) -> bool {
    left.head == right.head && left.generation == right.generation
}

pub fn decide(
    ref_state: RefState,
    index: Option<IndexState>,
    next: Option<IndexState>,
) -> IndexRecovery {
    let index_matches = index.is_some_and(|index| matches(index, ref_state));

    if let Some(next) = next {
        if matches(next, ref_state) {
            return IndexRecovery::ApplyNext;
        }
        if !index_matches {
            return IndexRecovery::DiscardNextAndRebuildIndex;
        }
        return IndexRecovery::DiscardNext;
    }

    if index_matches {
        IndexRecovery::Nothing
    } else {
        IndexRecovery::RebuildIndex
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn oid(byte: u8) -> ObjectId {
        ObjectId::from_bytes([byte; 32])
    }

    #[test]
    fn old_old_none_is_normal() {
        let reference = RefState {
            head: oid(1),
            generation: 1,
        };
        let index = IndexState {
            head: oid(1),
            generation: 1,
        };
        assert_eq!(decide(reference, Some(index), None), IndexRecovery::Nothing);
    }

    #[test]
    fn new_old_new_applies_next() {
        let reference = RefState {
            head: oid(2),
            generation: 2,
        };
        let index = IndexState {
            head: oid(1),
            generation: 1,
        };
        let next = IndexState {
            head: oid(2),
            generation: 2,
        };
        assert_eq!(
            decide(reference, Some(index), Some(next)),
            IndexRecovery::ApplyNext
        );
    }

    #[test]
    fn new_new_none_is_normal() {
        let reference = RefState {
            head: oid(2),
            generation: 2,
        };
        let index = IndexState {
            head: oid(2),
            generation: 2,
        };
        assert_eq!(decide(reference, Some(index), None), IndexRecovery::Nothing);
    }

    #[test]
    fn old_old_new_discards_next() {
        let reference = RefState {
            head: oid(1),
            generation: 1,
        };
        let index = IndexState {
            head: oid(1),
            generation: 1,
        };
        let next = IndexState {
            head: oid(2),
            generation: 2,
        };
        assert_eq!(
            decide(reference, Some(index), Some(next)),
            IndexRecovery::DiscardNext
        );
    }

    #[test]
    fn new_mismatch_mismatch_discards_and_rebuilds() {
        let reference = RefState {
            head: oid(2),
            generation: 2,
        };
        let index = IndexState {
            head: oid(3),
            generation: 3,
        };
        let next = IndexState {
            head: oid(4),
            generation: 4,
        };
        assert_eq!(
            decide(reference, Some(index), Some(next)),
            IndexRecovery::DiscardNextAndRebuildIndex
        );
    }

    #[test]
    fn missing_index_rebuilds() {
        let reference = RefState {
            head: oid(2),
            generation: 2,
        };
        assert_eq!(decide(reference, None, None), IndexRecovery::RebuildIndex);
    }
}
