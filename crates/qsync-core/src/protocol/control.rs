//! SSH JSON Lines control messages.
//!
//! Message types: ready, file_info, config, error, finish, result. The types
//! stay in core so both client and server share one definition.

use std::io::{BufRead, Read, Write};

use serde::{Deserialize, Serialize};

use crate::checkpoint::{Bitmap, SourceIdentity};
use crate::chunk::ChunkPlan;
use crate::config::{
    CHUNK_SIZE_ALIGNMENT, MAX_CHUNK_SIZE, MAX_PARALLEL, MAX_QUIC_CONNECTIONS, MIN_CHUNK_SIZE,
    MIN_PARALLEL,
};
use crate::error::{ErrorCode, QsyncError, Result};

pub const PROTOCOL_VERSION: u32 = 3;
pub const MAX_CONTROL_LINE_BYTES: usize = 1024 * 1024;
pub const MAX_DEST_PATH_BYTES: usize = 4096;
pub const TOKEN_BYTES: usize = 32;
pub const TRANSFER_ID_BYTES: usize = 16;

/// Read `N` random bytes from the operating system. v0.1 targets Linux, where
/// `/dev/urandom` is available without another dependency.
pub fn random_bytes<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0u8; N];
    let mut source = std::fs::File::open("/dev/urandom")
        .map_err(|err| QsyncError::Internal(format!("open /dev/urandom: {err}")))?;
    source
        .read_exact(&mut bytes)
        .map_err(|err| QsyncError::Internal(format!("read /dev/urandom: {err}")))?;
    Ok(bytes)
}

pub fn random_token() -> Result<[u8; TOKEN_BYTES]> {
    random_bytes()
}

pub fn random_transfer_id() -> Result<[u8; TRANSFER_ID_BYTES]> {
    random_bytes()
}

/// Data-plane transport selected for one transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Transport {
    Tcp,
    Quic,
}

impl Transport {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Quic => "quic",
        }
    }
}

/// QUIC endpoints published in `ready`.
///
/// All connections use one certificate; `ports` has exactly `connections`
/// distinct UDP ports. Protocol v3 replaces the single `port` field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuicInfo {
    pub ports: Vec<u16>,
    /// BLAKE3-256 of the server certificate DER, lowercase hex.
    pub cert_hash: String,
    pub connections: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlMessage {
    Ready {
        protocol: u32,
        token: String,
        tcp_port: Option<u16>,
        quic: Option<QuicInfo>,
    },
    FileInfo {
        protocol: u32,
        transport: Transport,
        dest_path: String,
        overwrite: bool,
        file_size: u64,
        chunk_size: u32,
        parallel: u8,
        source: SourceIdentity,
    },
    Config {
        transfer_id: String,
        chunk_size: u32,
        resume_bitmap: String,
        completed_chunks: u64,
    },
    Error {
        code: u32,
        message: String,
    },
    Finish,
    Result {
        status: ResultStatus,
        bytes_sent: u64,
        elapsed_ms: u64,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ResultStatus {
    Ok,
}

impl ControlMessage {
    /// Validate fields that do not depend on the peer's file size.
    pub fn validate(&self) -> Result<()> {
        match self {
            Self::Ready {
                protocol,
                token,
                tcp_port,
                quic,
            } => {
                validate_protocol(*protocol)?;
                decode_hex_fixed::<TOKEN_BYTES>(token, "ready.token")?;
                if tcp_port.is_none() && quic.is_none() {
                    return Err(protocol_error(
                        "ready must provide tcp_port or quic information",
                    ));
                }
                if let Some(port) = tcp_port {
                    if *port == 0 {
                        return Err(protocol_error("ready.tcp_port must be non-zero"));
                    }
                }
                if let Some(quic) = quic {
                    if quic.connections == 0 || quic.connections as usize > MAX_QUIC_CONNECTIONS {
                        return Err(protocol_error(format!(
                            "ready.quic.connections must be 1..={MAX_QUIC_CONNECTIONS}"
                        )));
                    }
                    if quic.ports.len() != quic.connections as usize {
                        return Err(protocol_error(format!(
                            "ready.quic.ports has {} entries but connections is {}",
                            quic.ports.len(),
                            quic.connections
                        )));
                    }
                    for (index, port) in quic.ports.iter().enumerate() {
                        if *port == 0 {
                            return Err(protocol_error(format!(
                                "ready.quic.ports[{index}] must be non-zero"
                            )));
                        }
                        if quic.ports[..index].contains(port) {
                            return Err(protocol_error(format!(
                                "ready.quic.ports[{index}] duplicates an earlier port"
                            )));
                        }
                    }
                    decode_hex_fixed::<32>(&quic.cert_hash, "ready.quic.cert_hash")?;
                }
            }
            Self::FileInfo {
                protocol,
                dest_path,
                file_size,
                chunk_size,
                parallel,
                source,
                ..
            } => {
                validate_protocol(*protocol)?;
                validate_dest_path(dest_path)?;
                validate_chunk_size(*chunk_size)?;
                validate_parallel(*parallel)?;
                if source.size != *file_size {
                    return Err(protocol_error(
                        "file_info.source.size does not match file_info.file_size",
                    ));
                }
            }
            Self::Config {
                transfer_id,
                chunk_size,
                resume_bitmap,
                ..
            } => {
                decode_hex_fixed::<TRANSFER_ID_BYTES>(transfer_id, "config.transfer_id")?;
                validate_chunk_size(*chunk_size)?;
                validate_even_hex(resume_bitmap, "config.resume_bitmap")?;
            }
            Self::Error { code, message } => {
                if ErrorCode::from_wire(*code).is_none() {
                    return Err(protocol_error(format!(
                        "error.code {code} is not a valid qsync error code"
                    )));
                }
                if message.as_bytes().contains(&0) {
                    return Err(protocol_error("error.message must not contain NUL"));
                }
            }
            Self::Finish => {}
            Self::Result { .. } => {}
        }
        Ok(())
    }

    /// Decode `config.resume_bitmap` using the file size and the authoritative
    /// chunk size from the message. Returns `None` for non-config messages.
    pub fn resume_bitmap(&self, file_size: u64) -> Result<Option<Bitmap>> {
        let Self::Config {
            chunk_size,
            resume_bitmap,
            completed_chunks,
            ..
        } = self
        else {
            return Ok(None);
        };

        let plan = ChunkPlan::new(file_size, *chunk_size)?;
        let chunk_count = plan.chunk_count();
        let expected_bytes = Bitmap::byte_len(chunk_count)
            .map_err(|err| protocol_error(format!("invalid chunk count: {err}")))?;
        let bytes = decode_hex(resume_bitmap, expected_bytes, "config.resume_bitmap")?;
        let bitmap = Bitmap::from_bytes(chunk_count, bytes)
            .map_err(|err| protocol_error(format!("invalid config.resume_bitmap: {err}")))?;

        let actual = bitmap.count_set();
        if actual != *completed_chunks {
            return Err(protocol_error(format!(
                "config.completed_chunks is {completed_chunks}, bitmap has {actual}"
            )));
        }
        Ok(Some(bitmap))
    }
}

/// Read one JSON Lines control message. Returns `None` at a clean EOF.
pub fn read_message<R: BufRead>(reader: &mut R) -> Result<Option<ControlMessage>> {
    let Some(line) = read_line_limited(reader)? else {
        return Ok(None);
    };
    let message: ControlMessage = serde_json::from_str(&line)
        .map_err(|err| protocol_error(format!("invalid control JSON: {err}")))?;
    message.validate()?;
    Ok(Some(message))
}

/// Write one JSON Lines control message and flush it.
pub fn write_message<W: Write>(writer: &mut W, message: &ControlMessage) -> Result<()> {
    message.validate()?;
    let mut encoded = serde_json::to_vec(message)
        .map_err(|err| QsyncError::Internal(format!("encode control message: {err}")))?;
    if encoded.len() > MAX_CONTROL_LINE_BYTES {
        return Err(protocol_error(format!(
            "control message exceeds {MAX_CONTROL_LINE_BYTES} bytes"
        )));
    }
    encoded.push(b'\n');
    writer.write_all(&encoded)?;
    writer.flush()?;
    Ok(())
}

fn read_line_limited<R: BufRead>(reader: &mut R) -> Result<Option<String>> {
    let mut line = Vec::new();
    let mut saw_line = false;

    loop {
        let available = reader.fill_buf()?;
        if available.is_empty() {
            break;
        }
        saw_line = true;

        let (take, consumed, has_newline) =
            if let Some(pos) = available.iter().position(|byte| *byte == b'\n') {
                (pos, pos + 1, true)
            } else {
                (available.len(), available.len(), false)
            };

        if line.len() + take > MAX_CONTROL_LINE_BYTES {
            return Err(protocol_error(format!(
                "control line exceeds {MAX_CONTROL_LINE_BYTES} bytes"
            )));
        }
        line.extend_from_slice(&available[..take]);
        reader.consume(consumed);

        if has_newline {
            break;
        }
    }

    if !saw_line {
        return Ok(None);
    }
    if line.last() == Some(&b'\r') {
        line.pop();
    }
    if line.is_empty() {
        return Err(protocol_error("empty control line"));
    }

    let line =
        String::from_utf8(line).map_err(|_| protocol_error("control line is not valid UTF-8"))?;
    Ok(Some(line))
}

fn validate_protocol(protocol: u32) -> Result<()> {
    if protocol != PROTOCOL_VERSION {
        return Err(QsyncError::Incompatible(format!(
            "control protocol {protocol} is not supported (expected {PROTOCOL_VERSION})"
        )));
    }
    Ok(())
}

fn validate_dest_path(path: &str) -> Result<()> {
    if path.is_empty() {
        return Err(protocol_error("file_info.dest_path must not be empty"));
    }
    if path.len() > MAX_DEST_PATH_BYTES {
        return Err(protocol_error(format!(
            "file_info.dest_path exceeds {MAX_DEST_PATH_BYTES} bytes"
        )));
    }
    if path.as_bytes().contains(&0) {
        return Err(protocol_error("file_info.dest_path must not contain NUL"));
    }
    if path.ends_with('/') {
        return Err(protocol_error(
            "file_info.dest_path must name a file, not a directory",
        ));
    }
    Ok(())
}

fn validate_chunk_size(chunk_size: u32) -> Result<()> {
    if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size)
        || chunk_size % CHUNK_SIZE_ALIGNMENT != 0
    {
        return Err(protocol_error(format!(
            "chunk_size must be {MIN_CHUNK_SIZE}..={MAX_CHUNK_SIZE} and {CHUNK_SIZE_ALIGNMENT}-byte aligned"
        )));
    }
    Ok(())
}

fn validate_parallel(parallel: u8) -> Result<()> {
    if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&(parallel as usize)) {
        return Err(protocol_error(format!(
            "parallel must be {MIN_PARALLEL}..={MAX_PARALLEL}"
        )));
    }
    Ok(())
}

fn validate_lower_hex(value: &str, field: &str) -> Result<()> {
    if !value.bytes().all(is_lower_hex) {
        return Err(protocol_error(format!(
            "{field} must be lowercase hexadecimal"
        )));
    }
    Ok(())
}

fn validate_even_hex(value: &str, field: &str) -> Result<()> {
    validate_lower_hex(value, field)?;
    if value.len() % 2 != 0 {
        return Err(protocol_error(format!(
            "{field} must contain an even number of hex characters"
        )));
    }
    Ok(())
}

fn decode_hex(value: &str, expected_bytes: usize, field: &str) -> Result<Vec<u8>> {
    validate_lower_hex(value, field)?;
    let expected_chars = expected_bytes
        .checked_mul(2)
        .ok_or_else(|| protocol_error(format!("{field} is too large")))?;
    if value.len() != expected_chars {
        return Err(protocol_error(format!(
            "{field} is {} hex characters, expected {expected_chars}",
            value.len()
        )));
    }
    hex::decode(value).map_err(|err| protocol_error(format!("{field} is not valid hex: {err}")))
}

fn decode_hex_fixed<const N: usize>(value: &str, field: &str) -> Result<[u8; N]> {
    let bytes = decode_hex(value, N, field)?;
    bytes
        .try_into()
        .map_err(|_| protocol_error(format!("{field} has invalid length")))
}

fn is_lower_hex(byte: u8) -> bool {
    byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)
}

fn protocol_error(message: impl Into<String>) -> QsyncError {
    QsyncError::Protocol(message.into())
}

#[cfg(test)]
mod tests {
    use std::io::BufReader;

    use super::*;

    fn token() -> String {
        "ab".repeat(TOKEN_BYTES)
    }

    fn transfer_id() -> String {
        "cd".repeat(TRANSFER_ID_BYTES)
    }

    fn source() -> SourceIdentity {
        SourceIdentity {
            size: 160 * 1024 * 1024,
            mtime_ns: 1_700_000_000_123_456_789,
            ino: 42,
            dev: 7,
        }
    }

    fn messages() -> Vec<ControlMessage> {
        vec![
            ControlMessage::Ready {
                protocol: PROTOCOL_VERSION,
                token: token(),
                tcp_port: Some(41000),
                quic: Some(QuicInfo {
                    ports: vec![41000, 41001],
                    cert_hash: "ef".repeat(32),
                    connections: 2,
                }),
            },
            ControlMessage::FileInfo {
                protocol: PROTOCOL_VERSION,
                transport: Transport::Tcp,
                dest_path: "/tmp/out.bin".into(),
                overwrite: false,
                file_size: 160 * 1024 * 1024,
                chunk_size: 16 * 1024 * 1024,
                parallel: 8,
                source: source(),
            },
            ControlMessage::Config {
                transfer_id: transfer_id(),
                chunk_size: 16 * 1024 * 1024,
                resume_bitmap: "8101".into(),
                completed_chunks: 3,
            },
            ControlMessage::Error {
                code: 6,
                message: "bad frame".into(),
            },
            ControlMessage::Finish,
            ControlMessage::Result {
                status: ResultStatus::Ok,
                bytes_sent: 160 * 1024 * 1024,
                elapsed_ms: 1234,
            },
        ]
    }

    fn round_trip(message: &ControlMessage) -> ControlMessage {
        let mut encoded = Vec::new();
        write_message(&mut encoded, message).unwrap();
        let mut reader = BufReader::new(encoded.as_slice());
        read_message(&mut reader).unwrap().unwrap()
    }

    #[test]
    fn all_messages_round_trip() {
        for message in messages() {
            assert_eq!(round_trip(&message), message);
        }
    }

    #[test]
    fn wire_tags_are_snake_case() {
        let mut encoded = Vec::new();
        write_message(&mut encoded, &messages()[0]).unwrap();
        let text = String::from_utf8(encoded).unwrap();
        assert!(text.starts_with(r#"{"type":"ready""#), "{text}");
        assert!(text.ends_with('\n'));
    }

    #[test]
    fn large_u64_fields_stay_exact() {
        let mut encoded = Vec::new();
        write_message(&mut encoded, &messages()[1]).unwrap();
        let text = String::from_utf8(encoded).unwrap();
        assert!(text.contains(r#""mtime_ns":1700000000123456789"#), "{text}");
    }

    #[test]
    fn oversized_line_is_rejected() {
        let mut input = vec![b'a'; MAX_CONTROL_LINE_BYTES + 1];
        input.push(b'\n');
        let mut reader = BufReader::new(input.as_slice());
        assert!(matches!(
            read_line_limited(&mut reader),
            Err(QsyncError::Protocol(_))
        ));
    }

    #[test]
    fn crlf_and_eof_are_handled() {
        let mut reader = BufReader::new(b"{\"type\":\"finish\"}\r\n".as_slice());
        assert_eq!(
            read_message(&mut reader).unwrap(),
            Some(ControlMessage::Finish)
        );
        assert_eq!(read_message(&mut reader).unwrap(), None);
        let mut reader = BufReader::new(b"".as_slice());
        assert_eq!(read_message(&mut reader).unwrap(), None);
    }

    #[test]
    fn blank_line_is_a_protocol_error() {
        let mut reader = BufReader::new(b"\n".as_slice());
        assert!(matches!(
            read_message(&mut reader),
            Err(QsyncError::Protocol(_))
        ));
    }

    #[test]
    fn unknown_message_type_is_rejected() {
        let mut reader = BufReader::new(b"{\"type\":\"bogus\"}\n".as_slice());
        assert!(matches!(
            read_message(&mut reader),
            Err(QsyncError::Protocol(_))
        ));
    }

    #[test]
    fn protocol_mismatch_maps_to_incompatible() {
        let message = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION + 1,
            token: token(),
            tcp_port: Some(41000),
            quic: None,
        };
        assert_eq!(
            message.validate().unwrap_err().code(),
            ErrorCode::Incompatible
        );
    }

    #[test]
    fn invalid_token_is_rejected_without_echoing_it() {
        let message = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: "AB".repeat(TOKEN_BYTES),
            tcp_port: Some(41000),
            quic: None,
        };
        let error = message.validate().unwrap_err();
        assert_eq!(error.code(), ErrorCode::Protocol);
        assert!(!error.to_string().contains("AB"));
    }

    #[test]
    fn ready_requires_a_transport_and_valid_quic_info() {
        let ready = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: Some(41000),
            quic: None,
        };
        assert!(ready.validate().is_ok());

        let no_transport = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: None,
            quic: None,
        };
        assert!(no_transport.validate().is_err());

        let zero_tcp = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: Some(0),
            quic: None,
        };
        assert!(zero_tcp.validate().is_err());

        let zero_quic = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: None,
            quic: Some(QuicInfo {
                ports: vec![0],
                cert_hash: "ef".repeat(32),
                connections: 1,
            }),
        };
        assert!(zero_quic.validate().is_err());

        let bad_hash = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: None,
            quic: Some(QuicInfo {
                ports: vec![4433],
                cert_hash: "abcd".into(),
                connections: 1,
            }),
        };
        assert!(bad_hash.validate().is_err());

        let port_count_mismatch = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: None,
            quic: Some(QuicInfo {
                ports: vec![4433, 4434],
                cert_hash: "ef".repeat(32),
                connections: 1,
            }),
        };
        assert!(port_count_mismatch.validate().is_err());

        let duplicate_port = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: None,
            quic: Some(QuicInfo {
                ports: vec![4433, 4433],
                cert_hash: "ef".repeat(32),
                connections: 2,
            }),
        };
        assert!(duplicate_port.validate().is_err());

        let too_many_connections = ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: token(),
            tcp_port: None,
            quic: Some(QuicInfo {
                ports: (1..=17).collect(),
                cert_hash: "ef".repeat(32),
                connections: 17,
            }),
        };
        assert!(too_many_connections.validate().is_err());
    }

    #[test]
    fn file_info_fields_are_validated() {
        let base = ControlMessage::FileInfo {
            protocol: PROTOCOL_VERSION,
            transport: Transport::Tcp,
            dest_path: "/tmp/out.bin".into(),
            overwrite: false,
            file_size: 160 * 1024 * 1024,
            chunk_size: 16 * 1024 * 1024,
            parallel: 8,
            source: source(),
        };
        assert!(base.validate().is_ok());

        let mut trailing_slash = base.clone();
        if let ControlMessage::FileInfo { dest_path, .. } = &mut trailing_slash {
            *dest_path = "/tmp/".into();
        }
        assert!(trailing_slash.validate().is_err());

        let mut bad_chunk = base.clone();
        if let ControlMessage::FileInfo { chunk_size, .. } = &mut bad_chunk {
            *chunk_size = 3 * 1024 * 1024;
        }
        assert!(bad_chunk.validate().is_err());

        let mut bad_parallel = base.clone();
        if let ControlMessage::FileInfo { parallel, .. } = &mut bad_parallel {
            *parallel = 33;
        }
        assert!(bad_parallel.validate().is_err());

        let mut bad_source = base;
        if let ControlMessage::FileInfo { source, .. } = &mut bad_source {
            source.size += 1;
        }
        assert!(bad_source.validate().is_err());
    }

    #[test]
    fn config_bitmap_is_decoded_and_checked() {
        let config = ControlMessage::Config {
            transfer_id: transfer_id(),
            chunk_size: 16 * 1024 * 1024,
            resume_bitmap: "8101".into(),
            completed_chunks: 3,
        };
        assert!(config.validate().is_ok());
        let bitmap = config.resume_bitmap(160 * 1024 * 1024).unwrap().unwrap();
        assert_eq!(bitmap.chunk_count(), 10);
        assert_eq!(bitmap.count_set(), 3);
        assert!(bitmap.is_set(0).unwrap());
        assert!(bitmap.is_set(7).unwrap());
        assert!(bitmap.is_set(8).unwrap());
    }

    #[test]
    fn config_bitmap_length_count_and_padding_are_checked() {
        let wrong_length = ControlMessage::Config {
            transfer_id: transfer_id(),
            chunk_size: 16 * 1024 * 1024,
            resume_bitmap: "81".into(),
            completed_chunks: 1,
        };
        assert!(wrong_length.validate().is_ok());
        assert!(wrong_length.resume_bitmap(160 * 1024 * 1024).is_err());

        let wrong_count = ControlMessage::Config {
            transfer_id: transfer_id(),
            chunk_size: 16 * 1024 * 1024,
            resume_bitmap: "8101".into(),
            completed_chunks: 2,
        };
        assert!(wrong_count.resume_bitmap(160 * 1024 * 1024).is_err());

        let bad_padding = ControlMessage::Config {
            transfer_id: transfer_id(),
            chunk_size: 16 * 1024 * 1024,
            resume_bitmap: "0104".into(),
            completed_chunks: 1,
        };
        assert!(bad_padding.resume_bitmap(160 * 1024 * 1024).is_err());
    }

    #[test]
    fn invalid_error_code_is_rejected() {
        let message = ControlMessage::Error {
            code: 1,
            message: "x".into(),
        };
        assert!(message.validate().is_err());
    }

    #[test]
    fn result_status_is_ok() {
        let message = ControlMessage::Result {
            status: ResultStatus::Ok,
            bytes_sent: 1,
            elapsed_ms: 2,
        };
        let mut encoded = Vec::new();
        write_message(&mut encoded, &message).unwrap();
        let text = String::from_utf8(encoded).unwrap();
        assert!(text.contains(r#""status":"ok""#), "{text}");
    }
}
