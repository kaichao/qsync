//! Transfer configuration shared by the sender and receiver.

pub const DEFAULT_CHUNK_SIZE: u32 = 16 * 1024 * 1024;
/// QUIC default aligned with the 8 MiB per-stream window; see
/// docs/quic-data-plane.md.
pub const DEFAULT_QUIC_CHUNK_SIZE: u32 = 8 * 1024 * 1024;
pub const DEFAULT_PARALLEL: usize = 8;
pub const DEFAULT_BUFFER_SIZE: usize = 1024 * 1024;
pub const DEFAULT_READ_BUFFER_SIZE: usize = 64 * 1024;
pub const DEFAULT_MEMORY_CAP: usize = 1024 * 1024 * 1024;
pub const MAX_INFLIGHT_CHUNKS_PER_WORKER: usize = 2;
/// QUIC keeps one uncommitted chunk per stream to avoid queueing behind
/// the connection window; TCP keeps the pipelined default above.
pub const DEFAULT_QUIC_INFLIGHT_CHUNKS: usize = 1;

pub const MIN_CHUNK_SIZE: u32 = 4 * 1024 * 1024;
pub const MAX_CHUNK_SIZE: u32 = 64 * 1024 * 1024;
pub const CHUNK_SIZE_ALIGNMENT: u32 = 1024 * 1024;
pub const MIN_PARALLEL: usize = 1;
pub const MAX_PARALLEL: usize = 32;
pub const DEFAULT_QUIC_CONNECTIONS: usize = 1;
pub const MAX_QUIC_CONNECTIONS: usize = 16;
pub const DEFAULT_CHECKPOINT_BYTES: u64 = 16 * 1024 * 1024;
pub const DEFAULT_CHECKPOINT_INTERVAL_MS: u64 = 100;
/// Prototype C1 receiver: unacknowledged frames queued per worker.
pub const RECEIVER_SINGLE_WRITER_INFLIGHT_FRAMES: usize = 4;
/// Prototype C1 receiver: maximum bytes merged into one write batch.
pub const RECEIVER_SINGLE_WRITER_BATCH_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TransferConfig {
    pub file_size: u64,
    pub chunk_size: u32,
    pub parallel: usize,
    pub memory_limit: usize,
}

impl TransferConfig {
    pub fn new(file_size: u64, chunk_size: u32, parallel: usize, memory_limit: usize) -> Self {
        Self {
            file_size,
            chunk_size,
            parallel,
            memory_limit,
        }
    }
}

impl Default for TransferConfig {
    fn default() -> Self {
        Self {
            file_size: 0,
            chunk_size: DEFAULT_CHUNK_SIZE,
            parallel: DEFAULT_PARALLEL,
            memory_limit: DEFAULT_MEMORY_CAP,
        }
    }
}
