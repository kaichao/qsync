//! Core error type.

#[derive(Debug, thiserror::Error)]
pub enum QsyncError {
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),

    #[error("invalid configuration: {0}")]
    Config(String),

    #[error("protocol error: {0}")]
    Protocol(String),

    #[error("checkpoint error: {0}")]
    Checkpoint(String),

    #[error("source file changed during transfer")]
    SourceChanged,
}

pub type Result<T> = std::result::Result<T, QsyncError>;
