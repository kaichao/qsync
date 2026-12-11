//! Chunk scheduler.
//!
//! v0.1 uses an atomic next-chunk counter plus the completed bitmap; no
//! priority queues or dynamic chunk-size adjustment. M2 has no resume yet, so
//! this foundation only guarantees unique chunk ownership.

use std::sync::atomic::{AtomicU64, Ordering};

use crate::checkpoint::Bitmap;
use crate::chunk::{Chunk, ChunkPlan};
use crate::error::{QsyncError, Result};

pub struct ChunkScheduler {
    plan: ChunkPlan,
    next: AtomicU64,
    completed: Option<Bitmap>,
}

impl ChunkScheduler {
    pub fn new(plan: ChunkPlan) -> Self {
        Self {
            plan,
            next: AtomicU64::new(0),
            completed: None,
        }
    }

    /// Skip chunks already marked in a resume bitmap.
    pub fn with_completed(plan: ChunkPlan, completed: Bitmap) -> Result<Self> {
        if completed.chunk_count() != plan.chunk_count() {
            return Err(QsyncError::Checkpoint(format!(
                "resume bitmap covers {} chunks, plan has {}",
                completed.chunk_count(),
                plan.chunk_count()
            )));
        }
        Ok(Self {
            plan,
            next: AtomicU64::new(0),
            completed: Some(completed),
        })
    }

    pub fn plan(&self) -> &ChunkPlan {
        &self.plan
    }

    /// Atomically claim the next chunk, skipping completed chunks when a resume
    /// bitmap is attached. Returns `None` once all chunks have been claimed.
    pub fn next_chunk(&self) -> Option<Chunk> {
        loop {
            let id = self.next.fetch_add(1, Ordering::Relaxed);
            let chunk = self.plan.chunk(id)?;
            if let Some(completed) = &self.completed {
                let skip = completed
                    .is_set(id)
                    .expect("resume bitmap covers the scheduler plan");
                if skip {
                    continue;
                }
            }
            return Some(chunk);
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::thread;

    use super::*;

    #[test]
    fn every_chunk_is_claimed_once() {
        let plan = ChunkPlan::new(1000, 16).unwrap();
        let scheduler = Arc::new(ChunkScheduler::new(plan));

        let mut handles = Vec::new();
        for _ in 0..4 {
            let scheduler = Arc::clone(&scheduler);
            handles.push(thread::spawn(move || {
                let mut ids = Vec::new();
                while let Some(chunk) = scheduler.next_chunk() {
                    ids.push(chunk.id);
                }
                ids
            }));
        }

        let mut ids: Vec<u64> = handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect();
        ids.sort_unstable();

        assert_eq!(ids, (0..plan.chunk_count()).collect::<Vec<_>>());
        assert!(scheduler.next_chunk().is_none());
    }

    #[test]
    fn empty_plan_has_no_chunks() {
        let scheduler = ChunkScheduler::new(ChunkPlan::new(0, 16).unwrap());
        assert!(scheduler.next_chunk().is_none());
    }

    #[test]
    fn completed_chunks_are_skipped() {
        let plan = ChunkPlan::new(100, 16).unwrap();
        let mut completed = Bitmap::new(plan.chunk_count()).unwrap();
        completed.set(1).unwrap();
        completed.set(4).unwrap();

        let scheduler = ChunkScheduler::with_completed(plan, completed).unwrap();
        let mut ids = Vec::new();
        while let Some(chunk) = scheduler.next_chunk() {
            ids.push(chunk.id);
        }
        assert_eq!(ids, vec![0, 2, 3, 5, 6]);
    }

    #[test]
    fn resume_bitmap_must_match_plan() {
        let plan = ChunkPlan::new(100, 16).unwrap();
        let completed = Bitmap::new(plan.chunk_count() + 1).unwrap();
        assert!(ChunkScheduler::with_completed(plan, completed).is_err());
    }
}
