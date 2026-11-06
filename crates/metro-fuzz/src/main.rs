#![forbid(unsafe_code)]

//! Deterministic decode fuzzer (R10).
//!
//! Mutates valid object / index / ref encodings and pure random buffers, then
//! runs every decoder. The process exits non-zero on a panic; the offending
//! input is written to `fuzz-failure.bin`.
//!
//! Usage: `cargo run --release -p metro-fuzz -- [iterations] [seed]`

use std::panic::{self, AssertUnwindSafe};
use std::process::ExitCode;

use metro_core::refs::decode_ref;
use metro_core::{Index, IndexEntry};
use metro_domain::{
    Blob, Commit, FileMode, Identity, LineId, Object, ObjectId, Tree, TreeEntry, TreeEntryKind,
};
use metro_format::{decode_object, encode_object, object_id};

const MAX_INPUT_BYTES: usize = 4096;
const MAX_OBJECT_BYTES: u32 = 64 * 1024;

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn below(&mut self, limit: usize) -> usize {
        if limit == 0 {
            0
        } else {
            (self.next() % limit as u64) as usize
        }
    }
}

fn corpus() -> Vec<Vec<u8>> {
    let blob = Object::Blob(Blob::new(b"hello fuzz\n".to_vec()));
    let blob_bytes = encode_object(&blob).unwrap();
    let blob_id = object_id(&blob_bytes);

    let entry = TreeEntry::new("a.txt", FileMode::Regular, TreeEntryKind::Blob, blob_id).unwrap();
    let tree = Object::Tree(Tree::new(vec![entry]).unwrap());
    let tree_bytes = encode_object(&tree).unwrap();
    let tree_id = object_id(&tree_bytes);

    let identity = Identity::new("Test", "test@example.com", 0, 0);
    let commit = Object::Commit(
        Commit::new(
            vec![ObjectId::ZERO],
            tree_id,
            identity.clone(),
            identity,
            "fuzz message",
            LineId::ZERO,
        )
        .unwrap(),
    );
    let commit_bytes = encode_object(&commit).unwrap();

    let index = Index::new(
        LineId::ZERO,
        ObjectId::ZERO,
        0,
        0,
        vec![IndexEntry::new("a.txt", FileMode::Regular, blob_id, 11, 0, 0, [0; 24], 0).unwrap()],
    )
    .unwrap();
    let index_bytes = index.encode().unwrap();

    let mut reference = Vec::with_capacity(84);
    reference.extend_from_slice(b"METROREF");
    reference.extend_from_slice(&1u32.to_le_bytes());
    reference.extend_from_slice(ObjectId::ZERO.as_bytes());
    reference.extend_from_slice(&0u64.to_le_bytes());
    let checksum = object_id(&reference);
    reference.extend_from_slice(checksum.as_bytes());

    vec![
        blob_bytes,
        tree_bytes,
        commit_bytes,
        index_bytes,
        reference,
        Vec::new(),
    ]
}

fn mutate(rng: &mut Rng, corpus: &[Vec<u8>]) -> Vec<u8> {
    // One quarter of the inputs are pure random bytes.
    if rng.below(4) == 0 {
        let len = rng.below(MAX_INPUT_BYTES + 1);
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            bytes.push(rng.next() as u8);
        }
        return bytes;
    }

    let mut bytes = corpus[rng.below(corpus.len())].clone();
    let mutations = 1 + rng.below(8);
    for _ in 0..mutations {
        match rng.below(4) {
            0 if !bytes.is_empty() => {
                let index = rng.below(bytes.len());
                bytes[index] ^= (rng.next() as u8) | 1;
            }
            1 if !bytes.is_empty() => {
                let len = rng.below(bytes.len() + 1);
                bytes.truncate(len);
            }
            2 => {
                let index = rng.below(bytes.len() + 1);
                let value = rng.next() as u8;
                bytes.insert(index, value);
            }
            _ if bytes.len() < MAX_INPUT_BYTES => {
                let extra = 1 + rng.below(64);
                for _ in 0..extra {
                    bytes.push(rng.next() as u8);
                }
            }
            _ => {}
        }
    }
    bytes
}

fn rechecksum(bytes: &[u8]) -> Vec<u8> {
    if bytes.len() <= 32 {
        return bytes.to_vec();
    }
    let split = bytes.len() - 32;
    let mut out = bytes[..split].to_vec();
    let checksum = object_id(&out);
    out.extend_from_slice(checksum.as_bytes());
    out
}

fn run_decoders(bytes: &[u8]) {
    let _ = decode_object(bytes, MAX_OBJECT_BYTES);
    let _ = Index::decode(bytes, LineId::ZERO);
    let _ = decode_ref(bytes);
}

fn main() -> ExitCode {
    let mut args = std::env::args().skip(1);
    let iterations: u64 = args
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(1_000_000);
    let seed: u64 = args
        .next()
        .and_then(|value| value.parse().ok())
        .unwrap_or(0x9e37_79b9_7f4a_7c15);

    let corpus = corpus();
    let mut rng = Rng(seed);
    let start = std::time::Instant::now();
    let mut checkpoint = std::time::Instant::now();
    let reported_every = 100_000u64.min(iterations.max(1));

    for iteration in 0..iterations {
        let bytes = mutate(&mut rng, &corpus);
        // Recompute the trailing checksum for some inputs so the index/ref
        // field parsers are exercised too (not just the checksum check).
        let checksummed = rechecksum(&bytes);
        let outcome = panic::catch_unwind(AssertUnwindSafe(|| {
            run_decoders(&bytes);
            run_decoders(&checksummed);
        }));
        if let Err(_payload) = outcome {
            let _ = std::fs::write("fuzz-failure.bin", &bytes);
            eprintln!(
                "panic at iteration {iteration} (seed {seed}, {} bytes); input saved to fuzz-failure.bin",
                bytes.len()
            );
            return ExitCode::FAILURE;
        }
        if iteration > 0 && iteration % reported_every == 0 {
            let elapsed = checkpoint.elapsed().as_secs_f64();
            checkpoint = std::time::Instant::now();
            eprintln!(
                "{iteration}/{iterations} iterations ({:.0}/s)",
                reported_every as f64 / elapsed.max(1e-9)
            );
        }
    }

    let elapsed = start.elapsed().as_secs_f64();
    println!(
        "fuzz ok: {iterations} iterations, seed {seed}, {:.1}s ({:.0}/s)",
        elapsed,
        iterations as f64 / elapsed.max(1e-9)
    );
    ExitCode::SUCCESS
}
