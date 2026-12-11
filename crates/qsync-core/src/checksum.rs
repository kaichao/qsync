//! BLAKE3 helpers.
//!
//! A frame checksum is `BLAKE3-256(payload)`. A chunk hash is BLAKE3 over the
//! sequence of frame checksums, so each payload is hashed only once.

use std::fs::File;
use std::io::Read;
use std::path::Path;

use crate::error::Result;

pub const HASH_LEN: usize = 32;

/// BLAKE3-256 of one frame payload.
pub fn frame_checksum(payload: &[u8]) -> [u8; HASH_LEN] {
    *blake3::hash(payload).as_bytes()
}

/// Incremental per-chunk hash built from per-frame checksums.
#[derive(Debug, Clone)]
pub struct ChunkHasher {
    hasher: blake3::Hasher,
}

impl ChunkHasher {
    pub fn new() -> Self {
        Self {
            hasher: blake3::Hasher::new(),
        }
    }

    /// Feed one frame checksum. Frames must be fed in wire order.
    pub fn update_frame(&mut self, checksum: &[u8; HASH_LEN]) {
        self.hasher.update(checksum);
    }

    pub fn finalize(self) -> [u8; HASH_LEN] {
        *self.hasher.finalize().as_bytes()
    }
}

impl Default for ChunkHasher {
    fn default() -> Self {
        Self::new()
    }
}

/// BLAKE3-256 of a byte stream.
pub fn hash_reader<R: Read>(mut reader: R) -> Result<[u8; HASH_LEN]> {
    let mut hasher = blake3::Hasher::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let read = reader.read(&mut buf)?;
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(*hasher.finalize().as_bytes())
}

/// BLAKE3-256 of a file. Used by tests and the M2 prototype; v0.1 does not
/// hash the whole file during a normal transfer.
pub fn hash_file(path: impl AsRef<Path>) -> Result<[u8; HASH_LEN]> {
    hash_reader(File::open(path)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_checksum_matches_blake3() {
        let data = b"qsync frame payload";
        assert_eq!(frame_checksum(data), *blake3::hash(data).as_bytes());
    }

    #[test]
    fn chunk_hash_is_blake3_of_frame_checksums() {
        let first = frame_checksum(b"first frame");
        let second = frame_checksum(b"second frame");

        let mut chunk = ChunkHasher::new();
        chunk.update_frame(&first);
        chunk.update_frame(&second);

        let mut expected = blake3::Hasher::new();
        expected.update(&first);
        expected.update(&second);

        assert_eq!(chunk.finalize(), *expected.finalize().as_bytes());
    }

    #[test]
    fn empty_frame_has_a_real_checksum() {
        assert_eq!(frame_checksum(b""), *blake3::hash(b"").as_bytes());
    }
}
