//! Chunk completion bitmap (M3).
//!
//! One bit per chunk, low bit first. 100 GiB at 16 MiB chunks is about 800 B.

use crate::error::{QsyncError, Result};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Bitmap {
    bytes: Vec<u8>,
    chunk_count: u64,
}

impl Bitmap {
    /// Create a zeroed bitmap for `chunk_count` chunks.
    pub fn new(chunk_count: u64) -> Result<Self> {
        let bytes = vec![0u8; Self::byte_len(chunk_count)?];
        Ok(Self { bytes, chunk_count })
    }

    /// Number of bitmap bytes: `ceil(chunk_count / 8)`.
    pub fn byte_len(chunk_count: u64) -> Result<usize> {
        let len = chunk_count.div_ceil(8);
        let len = usize::try_from(len)
            .map_err(|_| QsyncError::Checkpoint("bitmap is too large for this platform".into()))?;
        if len > u32::MAX as usize {
            return Err(QsyncError::Checkpoint(
                "bitmap is too large for the meta format".into(),
            ));
        }
        Ok(len)
    }

    pub fn chunk_count(&self) -> u64 {
        self.chunk_count
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn is_set(&self, chunk_id: u64) -> Result<bool> {
        self.check_id(chunk_id)?;
        let byte = self.bytes[(chunk_id / 8) as usize];
        let mask = 1u8 << ((chunk_id % 8) as u32);
        Ok(byte & mask != 0)
    }

    pub fn set(&mut self, chunk_id: u64) -> Result<()> {
        self.check_id(chunk_id)?;
        let byte = &mut self.bytes[(chunk_id / 8) as usize];
        *byte |= 1u8 << ((chunk_id % 8) as u32);
        Ok(())
    }

    pub fn count_set(&self) -> u64 {
        self.bytes.iter().map(|byte| byte.count_ones() as u64).sum()
    }

    pub fn is_complete(&self) -> bool {
        self.count_set() == self.chunk_count
    }

    /// Build a bitmap from on-disk bytes, validating the length and unused
    /// high bits of the last byte.
    pub fn from_bytes(chunk_count: u64, bytes: Vec<u8>) -> Result<Self> {
        let expected = Self::byte_len(chunk_count)?;
        if bytes.len() != expected {
            return Err(QsyncError::Checkpoint(format!(
                "bitmap length is {}, expected {expected} for {chunk_count} chunks",
                bytes.len()
            )));
        }
        let bitmap = Self { bytes, chunk_count };
        bitmap.validate_padding()?;
        Ok(bitmap)
    }

    fn check_id(&self, chunk_id: u64) -> Result<()> {
        if chunk_id >= self.chunk_count {
            return Err(QsyncError::Checkpoint(format!(
                "chunk id {chunk_id} is out of range for {} chunks",
                self.chunk_count
            )));
        }
        Ok(())
    }

    fn validate_padding(&self) -> Result<()> {
        let used_bits = (self.chunk_count % 8) as u32;
        if used_bits == 0 {
            return Ok(());
        }
        let mask = (1u8 << used_bits) - 1;
        if let Some(last) = self.bytes.last() {
            if last & !mask != 0 {
                return Err(QsyncError::Checkpoint(
                    "bitmap has non-zero unused bits".into(),
                ));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bits_are_packed_low_bit_first() {
        let mut bitmap = Bitmap::new(10).unwrap();
        bitmap.set(0).unwrap();
        bitmap.set(7).unwrap();
        bitmap.set(8).unwrap();
        assert_eq!(bitmap.as_bytes(), &[0b1000_0001, 0b0000_0001]);
        assert!(bitmap.is_set(0).unwrap());
        assert!(!bitmap.is_set(1).unwrap());
        assert!(bitmap.is_set(7).unwrap());
        assert!(bitmap.is_set(8).unwrap());
        assert_eq!(bitmap.count_set(), 3);
    }

    #[test]
    fn invalid_chunk_id_is_rejected() {
        let mut bitmap = Bitmap::new(3).unwrap();
        assert!(bitmap.is_set(3).is_err());
        assert!(bitmap.set(3).is_err());
    }

    #[test]
    fn completion_uses_chunk_count_not_byte_padding() {
        let mut bitmap = Bitmap::new(3).unwrap();
        bitmap.set(0).unwrap();
        bitmap.set(1).unwrap();
        assert!(!bitmap.is_complete());
        bitmap.set(2).unwrap();
        assert!(bitmap.is_complete());
        assert_eq!(bitmap.as_bytes(), &[0b0000_0111]);
    }

    #[test]
    fn zero_chunk_bitmap_is_complete_and_empty() {
        let bitmap = Bitmap::new(0).unwrap();
        assert!(bitmap.as_bytes().is_empty());
        assert!(bitmap.is_complete());
        assert_eq!(bitmap.count_set(), 0);
    }

    #[test]
    fn from_bytes_checks_length() {
        assert!(Bitmap::from_bytes(10, vec![0u8; 1]).is_err());
        assert!(Bitmap::from_bytes(10, vec![0u8; 3]).is_err());
        assert!(Bitmap::from_bytes(10, vec![0u8; 2]).is_ok());
    }

    #[test]
    fn from_bytes_rejects_nonzero_padding_bits() {
        assert!(Bitmap::from_bytes(3, vec![0xFF]).is_err());
        assert!(Bitmap::from_bytes(8, vec![0xFF]).is_ok());
    }
}
