//! Core error type and wire/process error codes.

/// Exit code used when the user interrupts the process with Ctrl-C.
pub const EXIT_INTERRUPTED: u8 = 130;

/// Numeric error codes shared by control messages, data frames and exit status.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ErrorCode {
    Usage = 2,
    Ssh = 3,
    Connection = 4,
    Target = 5,
    Protocol = 6,
    SourceChanged = 7,
    DiskFull = 8,
    Incompatible = 9,
    Internal = 10,
}

impl ErrorCode {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub const fn as_u32(self) -> u32 {
        self as u32
    }

    /// Parse a code received on the wire. Ctrl-C (130) is a process exit code,
    /// not a protocol error code.
    pub const fn from_wire(code: u32) -> Option<Self> {
        match code {
            2 => Some(Self::Usage),
            3 => Some(Self::Ssh),
            4 => Some(Self::Connection),
            5 => Some(Self::Target),
            6 => Some(Self::Protocol),
            7 => Some(Self::SourceChanged),
            8 => Some(Self::DiskFull),
            9 => Some(Self::Incompatible),
            10 => Some(Self::Internal),
            _ => None,
        }
    }
}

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

    #[error("ssh error: {0}")]
    Ssh(String),

    #[error("data connection error: {0}")]
    DataConnection(String),

    #[error("target error: {0}")]
    Target(String),

    #[error("disk full")]
    DiskFull,

    #[error("incompatible protocol or metadata: {0}")]
    Incompatible(String),

    #[error("internal error: {0}")]
    Internal(String),
}

impl QsyncError {
    pub fn code(&self) -> ErrorCode {
        match self {
            Self::Io(err) if err.raw_os_error() == Some(libc::ENOSPC) => ErrorCode::DiskFull,
            Self::Io(_) => ErrorCode::Target,
            Self::Config(_) => ErrorCode::Usage,
            Self::Protocol(_) => ErrorCode::Protocol,
            Self::Checkpoint(_) => ErrorCode::Incompatible,
            Self::SourceChanged => ErrorCode::SourceChanged,
            Self::Ssh(_) => ErrorCode::Ssh,
            Self::DataConnection(_) => ErrorCode::Connection,
            Self::Target(_) => ErrorCode::Target,
            Self::DiskFull => ErrorCode::DiskFull,
            Self::Incompatible(_) => ErrorCode::Incompatible,
            Self::Internal(_) => ErrorCode::Internal,
        }
    }

    pub fn exit_code(&self) -> u8 {
        self.code().as_u8()
    }

    /// Rebuild an error received from the remote peer. Unknown codes are
    /// protocol errors.
    pub fn from_code(code: u32, message: String) -> Self {
        match ErrorCode::from_wire(code) {
            Some(ErrorCode::Usage) => Self::Config(message),
            Some(ErrorCode::Ssh) => Self::Ssh(message),
            Some(ErrorCode::Connection) => Self::DataConnection(message),
            Some(ErrorCode::Target) => Self::Target(message),
            Some(ErrorCode::Protocol) => Self::Protocol(message),
            Some(ErrorCode::SourceChanged) => Self::SourceChanged,
            Some(ErrorCode::DiskFull) => Self::DiskFull,
            Some(ErrorCode::Incompatible) => Self::Incompatible(message),
            Some(ErrorCode::Internal) => Self::Internal(message),
            None => Self::Protocol(format!("remote error code {code}: {message}")),
        }
    }
}

pub type Result<T> = std::result::Result<T, QsyncError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_codes_round_trip() {
        for code in 2..=10 {
            let error_code = ErrorCode::from_wire(code).unwrap();
            assert_eq!(error_code.as_u32(), code);
            assert_eq!(error_code.as_u8(), code as u8);
        }
        assert!(ErrorCode::from_wire(1).is_none());
        assert!(ErrorCode::from_wire(130).is_none());
    }

    #[test]
    fn errors_map_to_spec_exit_codes() {
        assert_eq!(QsyncError::Config("x".into()).exit_code(), 2);
        assert_eq!(QsyncError::Ssh("x".into()).exit_code(), 3);
        assert_eq!(QsyncError::DataConnection("x".into()).exit_code(), 4);
        assert_eq!(QsyncError::Target("x".into()).exit_code(), 5);
        assert_eq!(QsyncError::Protocol("x".into()).exit_code(), 6);
        assert_eq!(QsyncError::SourceChanged.exit_code(), 7);
        assert_eq!(QsyncError::DiskFull.exit_code(), 8);
        assert_eq!(QsyncError::Incompatible("x".into()).exit_code(), 9);
        assert_eq!(QsyncError::Internal("x".into()).exit_code(), 10);
        assert_eq!(EXIT_INTERRUPTED, 130);
    }
}
