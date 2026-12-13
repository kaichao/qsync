//! Fixed 56-byte data frame header.
//!
//! Layout (big-endian):
//! ```text
//! 0   u8      frame_type
//! 1   [u8;3]  reserved
//! 4   u64     chunk_id
//! 12  u64     offset
//! 20  u32     length
//! 24  [u8;32] checksum
//! 56  ...     payload
//! ```

use std::io::{self, Read, Write};

use crate::checksum;
use crate::error::{QsyncError, Result};

pub const FRAME_HEADER_LEN: usize = 56;
pub const MAX_FRAME_PAYLOAD: usize = 1024 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum FrameType {
    ChunkData = 1,
    AckCommit = 2,
    Error = 3,
    Auth = 4,
    AuthOk = 5,
}

impl FrameType {
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    pub fn from_u8(value: u8) -> Option<Self> {
        match value {
            1 => Some(Self::ChunkData),
            2 => Some(Self::AckCommit),
            3 => Some(Self::Error),
            4 => Some(Self::Auth),
            5 => Some(Self::AuthOk),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub frame_type: FrameType,
    pub chunk_id: u64,
    pub offset: u64,
    pub length: u32,
    pub checksum: [u8; checksum::HASH_LEN],
}

impl FrameHeader {
    pub fn encode(&self) -> [u8; FRAME_HEADER_LEN] {
        let mut out = [0u8; FRAME_HEADER_LEN];
        self.encode_into(&mut out);
        out
    }

    /// Write the header into `out`, which must be exactly 56 bytes.
    pub fn encode_into(&self, out: &mut [u8]) {
        assert_eq!(
            out.len(),
            FRAME_HEADER_LEN,
            "frame header buffer must be {FRAME_HEADER_LEN} bytes"
        );
        out.fill(0);
        out[0] = self.frame_type.as_u8();
        out[4..12].copy_from_slice(&self.chunk_id.to_be_bytes());
        out[12..20].copy_from_slice(&self.offset.to_be_bytes());
        out[20..24].copy_from_slice(&self.length.to_be_bytes());
        out[24..56].copy_from_slice(&self.checksum);
    }

    pub fn decode(bytes: &[u8; FRAME_HEADER_LEN]) -> Result<Self> {
        let frame_type = FrameType::from_u8(bytes[0])
            .ok_or_else(|| QsyncError::Protocol(format!("unknown frame type {}", bytes[0])))?;
        if bytes[1..4].iter().any(|&byte| byte != 0) {
            return Err(QsyncError::Protocol(
                "reserved frame header bytes must be zero".into(),
            ));
        }
        let chunk_id = u64::from_be_bytes(bytes[4..12].try_into().expect("chunk id length"));
        let offset = u64::from_be_bytes(bytes[12..20].try_into().expect("offset length"));
        let length = u32::from_be_bytes(bytes[20..24].try_into().expect("length width"));
        if length as usize > MAX_FRAME_PAYLOAD {
            return Err(QsyncError::Protocol(format!(
                "frame payload too large: {length} bytes"
            )));
        }
        let mut header_checksum = [0u8; checksum::HASH_LEN];
        header_checksum.copy_from_slice(&bytes[24..56]);
        Ok(Self {
            frame_type,
            chunk_id,
            offset,
            length,
            checksum: header_checksum,
        })
    }
}

/// A frame whose payload borrows the reader's internal buffer.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    pub header: FrameHeader,
    pub payload: &'a [u8],
}

/// Streaming frame reader. Reuses one payload buffer per connection.
pub struct FrameReader<R> {
    inner: R,
    payload: Vec<u8>,
}

impl<R: Read> FrameReader<R> {
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            payload: Vec::new(),
        }
    }

    pub fn inner_mut(&mut self) -> &mut R {
        &mut self.inner
    }

    /// Read one frame. `Ok(None)` means a clean EOF at a frame boundary.
    pub fn next_frame(&mut self) -> Result<Option<Frame<'_>>> {
        let mut header_bytes = [0u8; FRAME_HEADER_LEN];
        if !read_exact_or_eof(&mut self.inner, &mut header_bytes)? {
            return Ok(None);
        }
        let header = FrameHeader::decode(&header_bytes)?;

        let length = header.length as usize;
        if self.payload.len() != length {
            self.payload.resize(length, 0);
        }
        self.inner.read_exact(&mut self.payload[..length])?;

        let actual = checksum::frame_checksum(&self.payload[..length]);
        if actual != header.checksum {
            return Err(QsyncError::Protocol(format!(
                "frame checksum mismatch: type={:?} chunk={} offset={}",
                header.frame_type, header.chunk_id, header.offset
            )));
        }

        Ok(Some(Frame {
            header,
            payload: &self.payload[..length],
        }))
    }
}

/// Write one frame, computing its checksum. Returns the checksum so callers can
/// feed it into a [`checksum::ChunkHasher`] if needed.
pub fn write_frame<W: Write + ?Sized>(
    writer: &mut W,
    frame_type: FrameType,
    chunk_id: u64,
    offset: u64,
    payload: &[u8],
) -> Result<[u8; checksum::HASH_LEN]> {
    if payload.len() > MAX_FRAME_PAYLOAD {
        return Err(QsyncError::Protocol(format!(
            "frame payload too large: {} bytes",
            payload.len()
        )));
    }
    let checksum = checksum::frame_checksum(payload);
    let header = FrameHeader {
        frame_type,
        chunk_id,
        offset,
        length: payload.len() as u32,
        checksum,
    };
    writer.write_all(&header.encode())?;
    writer.write_all(payload)?;
    Ok(checksum)
}

/// Encode `ACK_COMMIT`: `u32 count` followed by `count` u64 chunk ids.
pub fn encode_ack_commit(chunk_ids: &[u64]) -> Result<Vec<u8>> {
    let count = u32::try_from(chunk_ids.len())
        .map_err(|_| QsyncError::Protocol("too many chunk ids in ACK_COMMIT".into()))?;
    let length = 4usize
        .checked_add(
            chunk_ids
                .len()
                .checked_mul(8)
                .ok_or_else(|| QsyncError::Protocol("ACK_COMMIT length overflow".into()))?,
        )
        .ok_or_else(|| QsyncError::Protocol("ACK_COMMIT length overflow".into()))?;
    if length > MAX_FRAME_PAYLOAD {
        return Err(QsyncError::Protocol("ACK_COMMIT payload too large".into()));
    }

    let mut payload = Vec::with_capacity(length);
    payload.extend_from_slice(&count.to_be_bytes());
    for chunk_id in chunk_ids {
        payload.extend_from_slice(&chunk_id.to_be_bytes());
    }
    Ok(payload)
}

/// Encode `ERROR`: `u32 code` followed by a UTF-8 message.
pub fn encode_error(code: u32, message: &str) -> Result<Vec<u8>> {
    let message = message.as_bytes();
    let length = 4usize
        .checked_add(message.len())
        .ok_or_else(|| QsyncError::Protocol("ERROR payload length overflow".into()))?;
    if length > MAX_FRAME_PAYLOAD {
        return Err(QsyncError::Protocol("ERROR payload too large".into()));
    }
    let mut payload = Vec::with_capacity(length);
    payload.extend_from_slice(&code.to_be_bytes());
    payload.extend_from_slice(message);
    Ok(payload)
}

/// Decode `ERROR` into its numeric code and UTF-8 message.
pub fn decode_error(payload: &[u8]) -> Result<(u32, String)> {
    if payload.len() < 4 {
        return Err(QsyncError::Protocol(
            "ERROR payload shorter than code".into(),
        ));
    }
    let mut code_bytes = [0u8; 4];
    code_bytes.copy_from_slice(&payload[..4]);
    let code = u32::from_be_bytes(code_bytes);
    let message = std::str::from_utf8(&payload[4..])
        .map_err(|_| QsyncError::Protocol("ERROR message is not valid UTF-8".into()))?
        .to_string();
    Ok((code, message))
}

/// Decode `ACK_COMMIT`, validating that the payload length matches `count`.
pub fn decode_ack_commit(payload: &[u8]) -> Result<Vec<u64>> {
    if payload.len() < 4 {
        return Err(QsyncError::Protocol(
            "ACK_COMMIT payload shorter than count".into(),
        ));
    }
    let mut count_bytes = [0u8; 4];
    count_bytes.copy_from_slice(&payload[..4]);
    let count = u32::from_be_bytes(count_bytes) as usize;
    let expected = 4usize
        .checked_add(
            count
                .checked_mul(8)
                .ok_or_else(|| QsyncError::Protocol("ACK_COMMIT length overflow".into()))?,
        )
        .ok_or_else(|| QsyncError::Protocol("ACK_COMMIT length overflow".into()))?;
    if payload.len() != expected {
        return Err(QsyncError::Protocol(format!(
            "ACK_COMMIT length {} does not match count {}",
            payload.len(),
            count
        )));
    }

    let mut chunk_ids = Vec::with_capacity(count);
    for bytes in payload[4..].chunks_exact(8) {
        chunk_ids.push(u64::from_be_bytes(
            bytes.try_into().expect("chunk id width"),
        ));
    }
    Ok(chunk_ids)
}

/// Fill `buf` from `reader`. Returns `false` only if EOF occurs before any byte.
fn read_exact_or_eof<R: Read>(reader: &mut R, buf: &mut [u8]) -> Result<bool> {
    let mut filled = 0;
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) if filled == 0 => return Ok(false),
            Ok(0) => {
                return Err(QsyncError::Protocol(
                    "unexpected EOF inside frame header".into(),
                ));
            }
            Ok(read) => filled += read,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(QsyncError::Io(err)),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    fn sample_header() -> FrameHeader {
        FrameHeader {
            frame_type: FrameType::ChunkData,
            chunk_id: 0x0102_0304_0506_0708,
            offset: 0x1112_1314_1516_1718,
            length: 5,
            checksum: checksum::frame_checksum(b"hello"),
        }
    }

    #[test]
    fn header_roundtrip_and_layout() {
        let header = sample_header();
        let bytes = header.encode();

        assert_eq!(bytes[0], FrameType::ChunkData as u8);
        assert_eq!(&bytes[1..4], &[0, 0, 0]);
        assert_eq!(&bytes[4..12], &header.chunk_id.to_be_bytes());
        assert_eq!(&bytes[12..20], &header.offset.to_be_bytes());
        assert_eq!(&bytes[20..24], &header.length.to_be_bytes());
        assert_eq!(&bytes[24..56], &header.checksum);
        assert_eq!(FrameHeader::decode(&bytes).unwrap(), header);
    }

    #[test]
    fn header_rejects_reserved_bytes() {
        let mut bytes = sample_header().encode();
        bytes[1] = 1;
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(QsyncError::Protocol(_))
        ));
    }

    #[test]
    fn header_rejects_unknown_type() {
        let mut bytes = sample_header().encode();
        bytes[0] = 99;
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(QsyncError::Protocol(_))
        ));
    }

    #[test]
    fn header_rejects_oversized_payload() {
        let mut bytes = sample_header().encode();
        bytes[20..24].copy_from_slice(&((MAX_FRAME_PAYLOAD + 1) as u32).to_be_bytes());
        assert!(matches!(
            FrameHeader::decode(&bytes),
            Err(QsyncError::Protocol(_))
        ));
    }

    #[test]
    fn reader_handles_fragmented_header_and_payload() {
        struct OneByteReader<R>(R);

        impl<R: Read> Read for OneByteReader<R> {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                if buf.is_empty() {
                    return Ok(0);
                }
                self.0.read(&mut buf[..1])
            }
        }

        let mut wire = Vec::new();
        let checksum = write_frame(&mut wire, FrameType::ChunkData, 7, 4096, b"hello").unwrap();

        let mut reader = FrameReader::new(OneByteReader(Cursor::new(wire)));
        let frame = reader.next_frame().unwrap().unwrap();
        assert_eq!(frame.header.frame_type, FrameType::ChunkData);
        assert_eq!(frame.header.chunk_id, 7);
        assert_eq!(frame.header.offset, 4096);
        assert_eq!(frame.header.length, 5);
        assert_eq!(frame.header.checksum, checksum);
        assert_eq!(frame.payload, b"hello");
        assert!(reader.next_frame().unwrap().is_none());
    }

    #[test]
    fn reader_rejects_bad_checksum() {
        let mut wire = Vec::new();
        write_frame(&mut wire, FrameType::ChunkData, 0, 0, b"hello").unwrap();
        let last = wire.len() - 1;
        wire[last] ^= 0xff;

        let mut reader = FrameReader::new(Cursor::new(wire));
        assert!(matches!(reader.next_frame(), Err(QsyncError::Protocol(_))));
    }

    #[test]
    fn reader_rejects_partial_header() {
        let wire = sample_header().encode()[..10].to_vec();
        let mut reader = FrameReader::new(Cursor::new(wire));
        assert!(matches!(reader.next_frame(), Err(QsyncError::Protocol(_))));
    }

    #[test]
    fn ack_commit_roundtrip() {
        let payload = encode_ack_commit(&[9, 42, 1000]).unwrap();
        assert_eq!(decode_ack_commit(&payload).unwrap(), vec![9, 42, 1000]);

        let empty = encode_ack_commit(&[]).unwrap();
        assert_eq!(decode_ack_commit(&empty).unwrap(), Vec::<u64>::new());
    }

    #[test]
    fn ack_commit_rejects_malformed_payload() {
        assert!(decode_ack_commit(&[]).is_err());
        let payload = encode_ack_commit(&[1, 2]).unwrap();
        assert!(decode_ack_commit(&payload[..payload.len() - 1]).is_err());
        assert!(decode_ack_commit(&payload[..0]).is_err());
    }

    #[test]
    fn error_roundtrip() {
        let payload = encode_error(4, "bad token").unwrap();
        assert_eq!(decode_error(&payload).unwrap(), (4, "bad token".into()));
    }

    #[test]
    fn error_rejects_malformed_payload() {
        assert!(decode_error(&[]).is_err());
        assert!(decode_error(&[0, 0, 0, 4, 0xff]).is_err());
    }
}
