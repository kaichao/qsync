//! BLAKE3-256 summary of the whole source file, computed while chunks are
//! being sent.
//!
//! Workers read chunks in arbitrary order, so they cannot feed one shared
//! `Hasher` in file order. Instead each worker hashes its own chunk with
//! [`HasherExt::set_input_offset`] and records the chunk's chaining value.
//! Once every chunk is recorded, the root hash is rebuilt by merging the
//! chaining values in file order using the standard BLAKE3 tree layout.
//!
//! This requires the chunk size to be a power of two bytes (4/8/16/32/64 MiB),
//! so that every chunk boundary is also a BLAKE3 subtree boundary. The CLI
//! rejects `--blake3` with other chunk sizes.

use std::fs::File;
use std::io::Read;
use std::path::Path;
use std::sync::Mutex;

use blake3::hazmat::{self, HasherExt, Mode};

use crate::chunk::Chunk;
use crate::error::{QsyncError, Result};

/// BLAKE3 processes input in 1024-byte blocks.
const BLAKE3_BLOCK_LEN: u64 = 1024;
const HASH_BUFFER_SIZE: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug)]
struct ChunkDigest {
    cv: hazmat::ChainingValue,
    root: Option<blake3::Hash>,
    blocks: u64,
}

/// Collects per-chunk BLAKE3 digests from parallel workers and rebuilds the
/// root hash once every chunk has been recorded.
#[derive(Debug)]
pub struct Blake3Summary {
    digests: Mutex<Vec<Option<ChunkDigest>>>,
}

impl Blake3Summary {
    pub fn new(chunk_size: u32, chunk_count: u64) -> Result<Self> {
        if !chunk_size.is_power_of_two() {
            return Err(QsyncError::Config(
                "--blake3 requires a power-of-two chunk size (4/8/16/32/64 MiB)".into(),
            ));
        }
        let chunk_count = usize::try_from(chunk_count)
            .map_err(|_| QsyncError::Internal("blake3 chunk count does not fit usize".into()))?;
        Ok(Self {
            digests: Mutex::new(vec![None; chunk_count]),
        })
    }

    /// Record the digest of a fully hashed chunk. The hasher must have been
    /// initialized with `set_input_offset(chunk.offset)` and fed exactly the
    /// chunk payload.
    ///
    /// # Panics
    ///
    /// Panics if `chunk.id` is outside the chunk count given to [`new`].
    ///
    /// [`new`]: Self::new
    pub fn record(&self, chunk: Chunk, hasher: &blake3::Hasher) {
        let digest = ChunkDigest {
            cv: hasher.finalize_non_root(),
            // Hasher::finalize is only valid for a subtree that starts at
            // offset zero. That is the only case where the root hash comes
            // from a single chunk (a file no larger than one chunk).
            root: (chunk.offset == 0).then(|| hasher.finalize()),
            blocks: u64::from(chunk.length).div_ceil(BLAKE3_BLOCK_LEN),
        };
        let mut digests = self.digests.lock().expect("blake3 summary lock poisoned");
        digests[chunk.id as usize] = Some(digest);
    }

    /// Merge all recorded chunks into the root hash of the whole file.
    pub fn finalize(&self) -> Result<blake3::Hash> {
        let digests = self
            .digests
            .lock()
            .map_err(|_| QsyncError::Internal("blake3 summary lock poisoned".into()))?;
        let mut nodes = Vec::with_capacity(digests.len());
        for digest in digests.iter() {
            nodes.push(
                digest.ok_or_else(|| {
                    QsyncError::Internal("blake3 summary is missing chunks".into())
                })?,
            );
        }
        merge_root(&nodes)
    }
}

/// Compute the BLAKE3-256 hash of a whole file. Used when a resumed transfer
/// has every chunk already committed and no data is sent.
pub fn hash_file(path: &Path) -> Result<blake3::Hash> {
    let mut file = File::open(path)
        .map_err(|err| QsyncError::Target(format!("open source {}: {err}", path.display())))?;
    let mut hasher = blake3::Hasher::new();
    let mut buffer = vec![0u8; HASH_BUFFER_SIZE];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|err| QsyncError::Target(format!("read source: {err}")))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(hasher.finalize())
}

fn merge_root(nodes: &[ChunkDigest]) -> Result<blake3::Hash> {
    match nodes {
        [] => Ok(blake3::hash(b"")),
        [node] => node
            .root
            .ok_or_else(|| QsyncError::Internal("blake3 summary is missing the root hash".into())),
        _ => {
            let total: u64 = nodes.iter().map(|node| node.blocks).sum();
            let split = root_split(total);
            let (left, right) = split_nodes(nodes, split)?;
            let left_cv = subtree_cv(left)?;
            let right_cv = subtree_cv(right)?;
            Ok(hazmat::merge_subtrees_root(&left_cv, &right_cv, Mode::Hash))
        }
    }
}

fn subtree_cv(nodes: &[ChunkDigest]) -> Result<hazmat::ChainingValue> {
    if nodes.len() == 1 {
        return Ok(nodes[0].cv);
    }
    let total: u64 = nodes.iter().map(|node| node.blocks).sum();
    let split = root_split(total);
    let (left, right) = split_nodes(nodes, split)?;
    let left_cv = subtree_cv(left)?;
    let right_cv = subtree_cv(right)?;
    Ok(hazmat::merge_subtrees_non_root(
        &left_cv,
        &right_cv,
        Mode::Hash,
    ))
}

/// Size in BLAKE3 blocks of the left subtree of a node covering `total`
/// blocks: the largest power of two strictly below `total`, which is
/// `total / 2` when `total` itself is a power of two.
fn root_split(total: u64) -> u64 {
    debug_assert!(total > 1);
    let mut split = 1u64;
    while split <= total {
        split = split.saturating_mul(2);
    }
    split /= 2;
    if split == total {
        split /= 2;
    }
    split
}

/// Split `nodes` after the chunk where the cumulative block count reaches
/// `split`. Chunk boundaries must align with BLAKE3 subtree boundaries; with a
/// power-of-two chunk size this always holds for the last right-edge chunk.
fn split_nodes(nodes: &[ChunkDigest], split: u64) -> Result<(&[ChunkDigest], &[ChunkDigest])> {
    let mut blocks = 0u64;
    for (index, node) in nodes.iter().enumerate() {
        blocks += node.blocks;
        if blocks == split {
            return Ok(nodes.split_at(index + 1));
        }
        if blocks > split {
            break;
        }
    }
    Err(QsyncError::Internal(
        "blake3 summary chunk boundaries are not aligned with BLAKE3 subtrees".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chunk::ChunkPlan;

    fn fill_pattern(bytes: &mut [u8]) {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for byte in bytes {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = (state >> 24) as u8;
        }
    }

    fn summary_matches(file_size: u64, chunk_size: u32) {
        let mut data = vec![0u8; file_size as usize];
        fill_pattern(&mut data);
        let plan = ChunkPlan::new(file_size, chunk_size).unwrap();
        let summary = Blake3Summary::new(chunk_size, plan.chunk_count()).unwrap();
        // Insert chunks in reverse order to make sure the merge is by offset,
        // not by arrival order.
        let chunks: Vec<Chunk> = plan.iter().collect();
        for chunk in chunks.iter().rev() {
            let mut hasher = blake3::Hasher::new();
            hasher.set_input_offset(chunk.offset);
            let start = chunk.offset as usize;
            let end = start + chunk.length as usize;
            hasher.update(&data[start..end]);
            summary.record(*chunk, &hasher);
        }
        let expected = blake3::hash(&data);
        assert_eq!(
            summary.finalize().unwrap(),
            expected,
            "file_size={file_size} chunk_size={chunk_size}"
        );
    }

    #[test]
    fn merges_chunks_in_file_order() {
        let chunk = 4 * 1024 * 1024;
        for size in [
            0,
            1,
            1024,
            chunk - 1,
            chunk,
            chunk + 1,
            2 * chunk,
            3 * chunk,
            3 * chunk + 12345,
            5 * chunk + 9999,
        ] {
            summary_matches(size as u64, chunk as u32);
        }
    }

    #[test]
    fn merges_various_chunk_sizes() {
        for chunk_size in [4, 8, 16] {
            let chunk = chunk_size * 1024 * 1024;
            for size in [chunk + 1, 3 * chunk + 7, 6 * chunk + 1023] {
                summary_matches(size as u64, chunk as u32);
            }
        }
    }

    #[test]
    fn empty_file_matches_blake3() {
        let summary = Blake3Summary::new(4 * 1024 * 1024, 0).unwrap();
        assert_eq!(summary.finalize().unwrap(), blake3::hash(b""));
    }

    #[test]
    fn rejects_non_power_of_two_chunk_size() {
        assert!(Blake3Summary::new(5 * 1024 * 1024, 1).is_err());
    }

    #[test]
    fn hash_file_matches_blake3() {
        let dir = std::env::temp_dir().join(format!(
            "qsync-summary-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.bin");
        let mut data = vec![0u8; 3 * 1024 * 1024 + 17];
        fill_pattern(&mut data);
        std::fs::write(&path, &data).unwrap();
        assert_eq!(hash_file(&path).unwrap(), blake3::hash(&data));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
