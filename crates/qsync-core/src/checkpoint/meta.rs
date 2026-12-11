//! Binary metadata file (M3).
//!
//! Layout: 88-byte header + bitmap + per-chunk 32 B hashes + BLAKE3 checksum.
//! See `docs/v0.1-implementation-spec.md` section 8.2.

use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;

use serde::{Deserialize, Serialize};

use crate::checkpoint::bitmap::Bitmap;
use crate::checksum::HASH_LEN;
use crate::chunk::ChunkPlan;
use crate::error::{QsyncError, Result};

pub const META_MAGIC: [u8; 8] = *b"QSYNMETA";
pub const META_VERSION: u32 = 1;
pub const META_HEADER_LEN: usize = 88;
pub const META_CHECKSUM_LEN: usize = HASH_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceIdentity {
    pub size: u64,
    pub mtime_ns: i64,
    pub ino: u64,
    pub dev: u64,
}

impl SourceIdentity {
    pub fn from_metadata(metadata: &Metadata) -> Result<Self> {
        let mtime_ns = metadata
            .mtime()
            .checked_mul(1_000_000_000)
            .and_then(|seconds| seconds.checked_add(metadata.mtime_nsec()))
            .ok_or_else(|| {
                QsyncError::Checkpoint("source mtime does not fit in i64 nanoseconds".into())
            })?;
        Ok(Self {
            size: metadata.len(),
            mtime_ns,
            ino: metadata.ino(),
            dev: metadata.dev(),
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferMeta {
    pub transfer_id: [u8; 16],
    pub file_size: u64,
    pub chunk_size: u32,
    pub chunk_count: u64,
    pub source: SourceIdentity,
    pub bitmap: Bitmap,
    pub chunk_hashes: Vec<[u8; HASH_LEN]>,
}

impl TransferMeta {
    pub fn new(transfer_id: [u8; 16], plan: ChunkPlan, source: SourceIdentity) -> Result<Self> {
        let chunk_count = plan.chunk_count();
        let hash_count = hash_count(chunk_count)?;
        Ok(Self {
            transfer_id,
            file_size: plan.file_size(),
            chunk_size: plan.chunk_size(),
            chunk_count,
            source,
            bitmap: Bitmap::new(chunk_count)?,
            chunk_hashes: vec![[0u8; HASH_LEN]; hash_count],
        })
    }

    pub fn set_chunk_committed(&mut self, chunk_id: u64, hash: [u8; HASH_LEN]) -> Result<()> {
        let slot = self
            .chunk_hashes
            .get_mut(chunk_id as usize)
            .ok_or_else(|| {
                QsyncError::Checkpoint(format!(
                    "chunk id {chunk_id} is out of range for {} chunks",
                    self.chunk_count
                ))
            })?;
        *slot = hash;
        self.bitmap.set(chunk_id)
    }

    pub fn is_chunk_committed(&self, chunk_id: u64) -> Result<bool> {
        self.bitmap.is_set(chunk_id)
    }

    pub fn completed_chunks(&self) -> u64 {
        self.bitmap.count_set()
    }

    pub fn is_complete(&self) -> bool {
        self.bitmap.is_complete()
    }

    /// Validate all redundant length/geometry fields before serialization or
    /// after loading.
    pub fn validate(&self) -> Result<()> {
        let plan = ChunkPlan::new(self.file_size, self.chunk_size)
            .map_err(|err| QsyncError::Checkpoint(format!("invalid meta chunk geometry: {err}")))?;
        if plan.chunk_count() != self.chunk_count {
            return Err(QsyncError::Checkpoint(format!(
                "meta chunk_count is {}, expected {} from file_size/chunk_size",
                self.chunk_count,
                plan.chunk_count()
            )));
        }
        if self.bitmap.chunk_count() != self.chunk_count {
            return Err(QsyncError::Checkpoint(format!(
                "bitmap covers {} chunks, meta says {}",
                self.bitmap.chunk_count(),
                self.chunk_count
            )));
        }
        let expected_bitmap_len = Bitmap::byte_len(self.chunk_count)?;
        if self.bitmap.as_bytes().len() != expected_bitmap_len {
            return Err(QsyncError::Checkpoint(
                "bitmap byte length does not match chunk_count".into(),
            ));
        }
        let expected_hashes = hash_count(self.chunk_count)?;
        if self.chunk_hashes.len() != expected_hashes {
            return Err(QsyncError::Checkpoint(format!(
                "meta has {} chunk hashes, expected {expected_hashes}",
                self.chunk_hashes.len()
            )));
        }
        for (chunk_id, hash) in self.chunk_hashes.iter().enumerate() {
            if !self.bitmap.is_set(chunk_id as u64)? && *hash != [0u8; HASH_LEN] {
                return Err(QsyncError::Checkpoint(format!(
                    "uncommitted chunk {chunk_id} has a non-zero hash"
                )));
            }
        }
        Ok(())
    }

    /// Serialize to the on-disk format. The trailing checksum covers every
    /// preceding byte.
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.validate()?;

        let bitmap = self.bitmap.as_bytes();
        let bitmap_len = u32::try_from(bitmap.len())
            .map_err(|_| QsyncError::Checkpoint("bitmap is too large for meta".into()))?;
        let hashes_len = self
            .chunk_hashes
            .len()
            .checked_mul(HASH_LEN)
            .ok_or_else(|| QsyncError::Checkpoint("chunk hash section is too large".into()))?;
        let hashes_len = u32::try_from(hashes_len)
            .map_err(|_| QsyncError::Checkpoint("chunk hash section is too large".into()))?;

        let total_len = META_HEADER_LEN
            .checked_add(bitmap.len())
            .and_then(|len| len.checked_add(hashes_len as usize))
            .and_then(|len| len.checked_add(META_CHECKSUM_LEN))
            .ok_or_else(|| QsyncError::Checkpoint("meta is too large".into()))?;
        let mut out = vec![0u8; total_len];

        out[0..8].copy_from_slice(&META_MAGIC);
        write_u32(&mut out, 8, META_VERSION);
        out[12..28].copy_from_slice(&self.transfer_id);
        write_u64(&mut out, 28, self.file_size);
        write_u32(&mut out, 36, self.chunk_size);
        write_u64(&mut out, 40, self.chunk_count);
        write_u64(&mut out, 48, self.source.size);
        write_i64(&mut out, 56, self.source.mtime_ns);
        write_u64(&mut out, 64, self.source.ino);
        write_u64(&mut out, 72, self.source.dev);
        write_u32(&mut out, 80, bitmap_len);
        write_u32(&mut out, 84, hashes_len);

        let bitmap_start = META_HEADER_LEN;
        out[bitmap_start..bitmap_start + bitmap.len()].copy_from_slice(bitmap);

        let hashes_start = bitmap_start + bitmap.len();
        for (index, hash) in self.chunk_hashes.iter().enumerate() {
            let start = hashes_start + index * HASH_LEN;
            out[start..start + HASH_LEN].copy_from_slice(hash);
        }

        let checksum_start = total_len - META_CHECKSUM_LEN;
        let checksum = blake3::hash(&out[..checksum_start]);
        out[checksum_start..].copy_from_slice(checksum.as_bytes());
        Ok(out)
    }

    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < META_HEADER_LEN + META_CHECKSUM_LEN {
            return Err(QsyncError::Checkpoint("meta file is too short".into()));
        }
        if bytes[0..8] != META_MAGIC {
            return Err(QsyncError::Checkpoint("meta magic mismatch".into()));
        }
        let version = read_u32(bytes, 8);
        if version != META_VERSION {
            return Err(QsyncError::Checkpoint(format!(
                "unsupported meta version {version}, expected {META_VERSION}"
            )));
        }

        let bitmap_len = read_u32(bytes, 80) as usize;
        let hashes_len = read_u32(bytes, 84) as usize;
        if hashes_len % HASH_LEN != 0 {
            return Err(QsyncError::Checkpoint(
                "meta chunk hash section is not a multiple of 32 bytes".into(),
            ));
        }
        let expected_len = META_HEADER_LEN
            .checked_add(bitmap_len)
            .and_then(|len| len.checked_add(hashes_len))
            .and_then(|len| len.checked_add(META_CHECKSUM_LEN))
            .ok_or_else(|| QsyncError::Checkpoint("meta length fields overflow".into()))?;
        if expected_len != bytes.len() {
            return Err(QsyncError::Checkpoint(format!(
                "meta length is {}, expected {expected_len} from header fields",
                bytes.len()
            )));
        }

        let checksum_start = bytes.len() - META_CHECKSUM_LEN;
        let checksum = blake3::hash(&bytes[..checksum_start]);
        if checksum.as_bytes() != &bytes[checksum_start..] {
            return Err(QsyncError::Checkpoint("meta checksum mismatch".into()));
        }

        let transfer_id = bytes[12..28]
            .try_into()
            .expect("transfer_id slice has fixed length");
        let file_size = read_u64(bytes, 28);
        let chunk_size = read_u32(bytes, 36);
        let chunk_count = read_u64(bytes, 40);
        let source = SourceIdentity {
            size: read_u64(bytes, 48),
            mtime_ns: read_i64(bytes, 56),
            ino: read_u64(bytes, 64),
            dev: read_u64(bytes, 72),
        };

        let bitmap_start = META_HEADER_LEN;
        let bitmap_end = bitmap_start + bitmap_len;
        let bitmap = Bitmap::from_bytes(chunk_count, bytes[bitmap_start..bitmap_end].to_vec())?;

        let mut chunk_hashes = Vec::with_capacity(hashes_len / HASH_LEN);
        for index in 0..hashes_len / HASH_LEN {
            let start = bitmap_end + index * HASH_LEN;
            chunk_hashes.push(
                bytes[start..start + HASH_LEN]
                    .try_into()
                    .expect("chunk hash slice has fixed length"),
            );
        }

        let meta = Self {
            transfer_id,
            file_size,
            chunk_size,
            chunk_count,
            source,
            bitmap,
            chunk_hashes,
        };
        meta.validate()?;
        Ok(meta)
    }
}

fn hash_count(chunk_count: u64) -> Result<usize> {
    let count = usize::try_from(chunk_count)
        .map_err(|_| QsyncError::Checkpoint("chunk_count is too large".into()))?;
    let bytes = count
        .checked_mul(HASH_LEN)
        .ok_or_else(|| QsyncError::Checkpoint("chunk hash section is too large".into()))?;
    if bytes > u32::MAX as usize {
        return Err(QsyncError::Checkpoint(
            "chunk hash section is too large for the meta format".into(),
        ));
    }
    Ok(count)
}

fn write_u32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn write_u64(out: &mut [u8], offset: usize, value: u64) {
    out[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

fn write_i64(out: &mut [u8], offset: usize, value: i64) {
    out[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("meta field has fixed length"),
    )
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("meta field has fixed length"),
    )
}

fn read_i64(bytes: &[u8], offset: usize) -> i64 {
    i64::from_be_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("meta field has fixed length"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn transfer_id() -> [u8; 16] {
        *b"0123456789abcdef"
    }

    fn source() -> SourceIdentity {
        SourceIdentity {
            size: 100,
            mtime_ns: 1_700_000_000_123_456_789,
            ino: 42,
            dev: 7,
        }
    }

    fn sample_meta() -> TransferMeta {
        let plan = ChunkPlan::new(100, 16).unwrap();
        let mut meta = TransferMeta::new(transfer_id(), plan, source()).unwrap();
        meta.set_chunk_committed(0, [1u8; HASH_LEN]).unwrap();
        meta.set_chunk_committed(6, [6u8; HASH_LEN]).unwrap();
        meta
    }

    #[test]
    fn header_layout_and_roundtrip() {
        let meta = sample_meta();
        let bytes = meta.encode().unwrap();

        assert_eq!(&bytes[0..8], b"QSYNMETA");
        assert_eq!(read_u32(&bytes, 8), META_VERSION);
        assert_eq!(&bytes[12..28], &transfer_id());
        assert_eq!(read_u64(&bytes, 28), 100);
        assert_eq!(read_u32(&bytes, 36), 16);
        assert_eq!(read_u64(&bytes, 40), 7);
        assert_eq!(read_u64(&bytes, 48), 100);
        assert_eq!(read_i64(&bytes, 56), source().mtime_ns);
        assert_eq!(read_u64(&bytes, 64), 42);
        assert_eq!(read_u64(&bytes, 72), 7);
        assert_eq!(read_u32(&bytes, 80), 1);
        assert_eq!(read_u32(&bytes, 84), 7 * 32);
        assert_eq!(
            bytes.len(),
            META_HEADER_LEN + 1 + 7 * HASH_LEN + META_CHECKSUM_LEN
        );

        let decoded = TransferMeta::decode(&bytes).unwrap();
        assert_eq!(decoded, meta);
        assert!(decoded.is_chunk_committed(0).unwrap());
        assert!(!decoded.is_chunk_committed(1).unwrap());
        assert!(!decoded.is_complete());
        assert_eq!(decoded.completed_chunks(), 2);
    }

    #[test]
    fn empty_file_meta_roundtrips() {
        let plan = ChunkPlan::new(0, 16).unwrap();
        let meta = TransferMeta::new(
            transfer_id(),
            plan,
            SourceIdentity {
                size: 0,
                ..source()
            },
        )
        .unwrap();
        let bytes = meta.encode().unwrap();
        assert_eq!(bytes.len(), META_HEADER_LEN + META_CHECKSUM_LEN);
        let decoded = TransferMeta::decode(&bytes).unwrap();
        assert_eq!(decoded, meta);
        assert!(decoded.is_complete());
    }

    #[test]
    fn out_of_range_chunk_is_rejected() {
        let mut meta = sample_meta();
        assert!(meta.set_chunk_committed(7, [7u8; HASH_LEN]).is_err());
        assert!(meta.is_chunk_committed(7).is_err());
    }

    #[test]
    fn bad_magic_version_and_truncation_are_rejected() {
        let bytes = sample_meta().encode().unwrap();

        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert!(TransferMeta::decode(&bad).is_err());

        let mut bad = bytes.clone();
        bad[11] = 2;
        assert!(TransferMeta::decode(&bad).is_err());

        assert!(TransferMeta::decode(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn checksum_corruption_is_rejected() {
        let bytes = sample_meta().encode().unwrap();

        let mut bad = bytes.clone();
        bad[20] ^= 0x01;
        assert!(TransferMeta::decode(&bad).is_err());

        let mut bad = bytes;
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        assert!(TransferMeta::decode(&bad).is_err());
    }

    #[test]
    fn inconsistent_length_fields_are_rejected() {
        let bytes = sample_meta().encode().unwrap();

        let mut bad = bytes.clone();
        bad[80..84].copy_from_slice(&9u32.to_be_bytes());
        assert!(TransferMeta::decode(&bad).is_err());

        let mut meta = sample_meta();
        meta.chunk_hashes.pop();
        assert!(meta.encode().is_err());
    }

    #[test]
    fn uncommitted_chunk_hashes_must_be_zero() {
        let plan = ChunkPlan::new(100, 16).unwrap();
        let mut meta = TransferMeta::new(transfer_id(), plan, source()).unwrap();
        meta.chunk_hashes[0] = [0xAA; HASH_LEN];
        assert!(meta.encode().is_err());
    }

    #[test]
    fn source_identity_captures_metadata() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "qsync-meta-source-{}-{nanos}.bin",
            std::process::id()
        ));
        std::fs::write(&path, b"source").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let identity = SourceIdentity::from_metadata(&metadata).unwrap();
        assert_eq!(identity.size, 6);
        assert_eq!(identity.ino, metadata.ino());
        assert_eq!(identity.dev, metadata.dev());
        std::fs::remove_file(&path).ok();
    }
}
