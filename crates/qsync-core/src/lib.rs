//! qsync data-plane core.
//!
//! This crate is deliberately transport- and CLI-agnostic. It owns chunk math,
//! scheduling, framing, checkpoint/meta handling, file I/O and the TCP data
//! plane. SSH, CLI parsing and process lifecycle live in the `qsync` binary.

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
pub mod transport;

pub use checkpoint::{Bitmap, SourceIdentity, TransferMeta};
pub use chunk::{Chunk, ChunkPlan};
pub use config::TransferConfig;
pub use error::{QsyncError, Result};
