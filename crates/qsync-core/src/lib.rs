//! qsync data-plane core.
//!
//! This crate is deliberately transport- and CLI-agnostic. It owns chunk math,
//! scheduling, framing, checkpoint/meta handling, file I/O and the blocking
//! data plane. SSH, CLI parsing and process lifecycle live in the `qsync`
//! binary.

pub mod buffer;
pub mod checkpoint;
pub mod checksum;
pub mod chunk;
pub mod config;
pub mod error;
pub mod fileio;
pub mod protocol;
pub mod resource;
pub mod scheduler;
pub mod summary;
pub mod transfer;

pub use checkpoint::{Bitmap, SourceIdentity, TransferMeta};
pub use chunk::{Chunk, ChunkPlan};
pub use config::TransferConfig;
pub use error::{ErrorCode, QsyncError, Result};
pub use summary::Blake3Summary;
pub use transfer::{
    DataStream, Progress, Receiver, ReceiverConfig, ReceiverOptions, ReceiverStats,
    ReceiverWriteMode, SenderOptions, SenderStats, StreamWrite, send, send_streams,
};
