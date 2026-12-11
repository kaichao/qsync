//! Reusable frame buffer for the sender path.
//!
//! The buffer reserves [`FRAME_HEADER_LEN`] bytes of headroom so a frame header
//! and its payload go out in one `write_all` instead of two writes.

use crate::error::{QsyncError, Result};
use crate::protocol::frame::{FRAME_HEADER_LEN, FrameHeader, MAX_FRAME_PAYLOAD};

pub struct FrameBuffer {
    storage: Vec<u8>,
    payload_len: usize,
}

impl FrameBuffer {
    pub fn new(max_payload: usize) -> Result<Self> {
        if max_payload == 0 || max_payload > MAX_FRAME_PAYLOAD {
            return Err(QsyncError::Config(format!(
                "frame buffer payload must be in 1..={MAX_FRAME_PAYLOAD} bytes"
            )));
        }
        Ok(Self {
            storage: vec![0u8; FRAME_HEADER_LEN + max_payload],
            payload_len: 0,
        })
    }

    /// Set the current payload length and return a mutable payload slice.
    pub fn payload_mut(&mut self, len: usize) -> Result<&mut [u8]> {
        if len > self.storage.len() - FRAME_HEADER_LEN {
            return Err(QsyncError::Config(format!(
                "frame payload {len} exceeds buffer capacity"
            )));
        }
        self.payload_len = len;
        Ok(&mut self.storage[FRAME_HEADER_LEN..FRAME_HEADER_LEN + len])
    }

    pub fn payload(&self) -> &[u8] {
        &self.storage[FRAME_HEADER_LEN..FRAME_HEADER_LEN + self.payload_len]
    }

    /// Write the frame header in front of the current payload.
    pub fn set_header(&mut self, header: &FrameHeader) -> Result<()> {
        if header.length as usize != self.payload_len {
            return Err(QsyncError::Config(
                "frame header length does not match payload length".into(),
            ));
        }
        header.encode_into(&mut self.storage[..FRAME_HEADER_LEN]);
        Ok(())
    }

    /// Header plus payload, ready for a single write.
    pub fn as_wire(&self) -> &[u8] {
        &self.storage[..FRAME_HEADER_LEN + self.payload_len]
    }
}

#[cfg(test)]
mod tests {
    use crate::checksum;
    use crate::protocol::frame::FrameType;

    use super::*;

    #[test]
    fn wire_contains_header_then_payload() {
        let mut buffer = FrameBuffer::new(1024).unwrap();
        buffer.payload_mut(3).unwrap().copy_from_slice(b"abc");

        let checksum = checksum::frame_checksum(buffer.payload());
        let header = FrameHeader {
            frame_type: FrameType::ChunkData,
            chunk_id: 7,
            offset: 9,
            length: 3,
            checksum,
        };
        buffer.set_header(&header).unwrap();

        let wire = buffer.as_wire();
        assert_eq!(wire.len(), FRAME_HEADER_LEN + 3);
        assert_eq!(&wire[..FRAME_HEADER_LEN], &header.encode());
        assert_eq!(&wire[FRAME_HEADER_LEN..], b"abc");
    }

    #[test]
    fn rejects_oversized_payload() {
        let mut buffer = FrameBuffer::new(4).unwrap();
        assert!(buffer.payload_mut(5).is_err());
    }

    #[test]
    fn rejects_mismatched_header_length() {
        let mut buffer = FrameBuffer::new(4).unwrap();
        buffer.payload_mut(2).unwrap().copy_from_slice(b"hi");
        let header = FrameHeader {
            frame_type: FrameType::ChunkData,
            chunk_id: 0,
            offset: 0,
            length: 3,
            checksum: [0u8; checksum::HASH_LEN],
        };
        assert!(buffer.set_header(&header).is_err());
    }
}
