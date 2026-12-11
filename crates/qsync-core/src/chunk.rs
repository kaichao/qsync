//! Chunk math. A chunk's position is derived from `(file_size, chunk_size, id)`;
//! the checkpoint only stores a bitmap and per-chunk hashes.

use crate::error::{QsyncError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chunk {
    pub id: u64,
    pub offset: u64,
    pub length: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ChunkPlan {
    file_size: u64,
    chunk_size: u32,
    chunk_count: u64,
}

impl ChunkPlan {
    pub fn new(file_size: u64, chunk_size: u32) -> Result<Self> {
        if chunk_size == 0 {
            return Err(QsyncError::Config("chunk_size must be > 0".into()));
        }
        let chunk_count = file_size.div_ceil(chunk_size as u64);
        Ok(Self {
            file_size,
            chunk_size,
            chunk_count,
        })
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn chunk_size(&self) -> u32 {
        self.chunk_size
    }

    pub fn chunk_count(&self) -> u64 {
        self.chunk_count
    }

    pub fn chunk(&self, id: u64) -> Option<Chunk> {
        if id >= self.chunk_count {
            return None;
        }
        let offset = id.checked_mul(self.chunk_size as u64)?;
        let remaining = self.file_size.checked_sub(offset)?;
        let length = remaining.min(self.chunk_size as u64) as u32;
        Some(Chunk { id, offset, length })
    }

    pub fn iter(&self) -> impl Iterator<Item = Chunk> + '_ {
        (0..self.chunk_count).filter_map(|id| self.chunk(id))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_multiple() {
        let plan = ChunkPlan::new(64, 16).unwrap();
        assert_eq!(plan.chunk_count(), 4);
        assert_eq!(
            plan.chunk(3),
            Some(Chunk {
                id: 3,
                offset: 48,
                length: 16
            })
        );
        assert_eq!(plan.chunk(4), None);
    }

    #[test]
    fn partial_last_chunk() {
        let plan = ChunkPlan::new(50, 16).unwrap();
        assert_eq!(plan.chunk_count(), 4);
        assert_eq!(plan.chunk(3).unwrap().length, 2);
        assert_eq!(plan.iter().map(|c| c.length).sum::<u32>(), 50);
    }

    #[test]
    fn empty_file() {
        let plan = ChunkPlan::new(0, 16).unwrap();
        assert_eq!(plan.chunk_count(), 0);
        assert_eq!(plan.iter().count(), 0);
    }

    #[test]
    fn zero_chunk_size_is_rejected() {
        assert!(ChunkPlan::new(100, 0).is_err());
    }
}
