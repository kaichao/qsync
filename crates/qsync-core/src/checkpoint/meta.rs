//! Binary metadata file (M3) and append-only journal (v2).
//!
//! v1 layout: 88-byte header + bitmap + per-chunk 32 B hashes + BLAKE3
//! checksum. v2 keeps the same snapshot prefix with `version = 2` and appends
//! zero or more `QSNJ` journal records after the snapshot.
//! See `docs/v0.1-implementation-spec.md` section 8.2.

use std::collections::HashSet;
use std::fs::Metadata;
use std::os::unix::fs::MetadataExt;

use serde::{Deserialize, Serialize};

use crate::checkpoint::bitmap::Bitmap;
use crate::checksum::HASH_LEN;
use crate::chunk::ChunkPlan;
use crate::error::{QsyncError, Result};

pub const META_MAGIC: [u8; 8] = *b"QSYNMETA";
pub const META_VERSION_V1: u32 = 1;
pub const META_VERSION_V2: u32 = 2;
pub const META_VERSION: u32 = META_VERSION_V2;
pub const META_HEADER_LEN: usize = 88;
pub const META_CHECKSUM_LEN: usize = HASH_LEN;

pub const JOURNAL_MAGIC: [u8; 4] = *b"QSNJ";
pub const JOURNAL_VERSION: u16 = 1;
pub const JOURNAL_HEADER_LEN: usize = 32;
pub const JOURNAL_ENTRY_LEN: usize = 8 + HASH_LEN;
/// Record header plus trailing checksum; excludes the chunk entries.
pub const JOURNAL_RECORD_OVERHEAD: usize = JOURNAL_HEADER_LEN + META_CHECKSUM_LEN;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceIdentity {
    pub size: u64,
    pub mtime_ns: i64,
    pub ino: u64,
    pub dev: u64,
}

impl SourceIdentity {
    pub fn from_metadata(metadata: &Metadata) -> Result<Self> {
        let mtime_ns = metadata
            .mtime()
            .checked_mul(1_000_000_000)
            .and_then(|seconds| seconds.checked_add(metadata.mtime_nsec()))
            .ok_or_else(|| {
                QsyncError::Checkpoint("source mtime does not fit in i64 nanoseconds".into())
            })?;
        Ok(Self {
            size: metadata.len(),
            mtime_ns,
            ino: metadata.ino(),
            dev: metadata.dev(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JournalEntry {
    pub chunk_id: u64,
    pub hash: [u8; HASH_LEN],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedMetaFile {
    pub meta: TransferMeta,
    pub version: u32,
    pub snapshot_len: usize,
    pub journal_len: usize,
    pub next_seq: u64,
    pub valid_end: usize,
    pub truncated_tail: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TransferMeta {
    pub transfer_id: [u8; 16],
    pub file_size: u64,
    pub chunk_size: u32,
    pub chunk_count: u64,
    pub source: SourceIdentity,
    pub bitmap: Bitmap,
    pub chunk_hashes: Vec<[u8; HASH_LEN]>,
}

impl TransferMeta {
    pub fn new(transfer_id: [u8; 16], plan: ChunkPlan, source: SourceIdentity) -> Result<Self> {
        let chunk_count = plan.chunk_count();
        let hash_count = hash_count(chunk_count)?;
        Ok(Self {
            transfer_id,
            file_size: plan.file_size(),
            chunk_size: plan.chunk_size(),
            chunk_count,
            source,
            bitmap: Bitmap::new(chunk_count)?,
            chunk_hashes: vec![[0u8; HASH_LEN]; hash_count],
        })
    }

    pub fn set_chunk_committed(&mut self, chunk_id: u64, hash: [u8; HASH_LEN]) -> Result<()> {
        let slot = self
            .chunk_hashes
            .get_mut(chunk_id as usize)
            .ok_or_else(|| {
                QsyncError::Checkpoint(format!(
                    "chunk id {chunk_id} is out of range for {} chunks",
                    self.chunk_count
                ))
            })?;
        *slot = hash;
        self.bitmap.set(chunk_id)
    }

    pub fn is_chunk_committed(&self, chunk_id: u64) -> Result<bool> {
        self.bitmap.is_set(chunk_id)
    }

    pub fn completed_chunks(&self) -> u64 {
        self.bitmap.count_set()
    }

    pub fn is_complete(&self) -> bool {
        self.bitmap.is_complete()
    }

    /// Validate all redundant length/geometry fields before serialization or
    /// after loading.
    pub fn validate(&self) -> Result<()> {
        let plan = ChunkPlan::new(self.file_size, self.chunk_size)
            .map_err(|err| QsyncError::Checkpoint(format!("invalid meta chunk geometry: {err}")))?;
        if plan.chunk_count() != self.chunk_count {
            return Err(QsyncError::Checkpoint(format!(
                "meta chunk_count is {}, expected {} from file_size/chunk_size",
                self.chunk_count,
                plan.chunk_count()
            )));
        }
        if self.bitmap.chunk_count() != self.chunk_count {
            return Err(QsyncError::Checkpoint(format!(
                "bitmap covers {} chunks, meta says {}",
                self.bitmap.chunk_count(),
                self.chunk_count
            )));
        }
        let expected_bitmap_len = Bitmap::byte_len(self.chunk_count)?;
        if self.bitmap.as_bytes().len() != expected_bitmap_len {
            return Err(QsyncError::Checkpoint(
                "bitmap byte length does not match chunk_count".into(),
            ));
        }
        let expected_hashes = hash_count(self.chunk_count)?;
        if self.chunk_hashes.len() != expected_hashes {
            return Err(QsyncError::Checkpoint(format!(
                "meta has {} chunk hashes, expected {expected_hashes}",
                self.chunk_hashes.len()
            )));
        }
        for (chunk_id, hash) in self.chunk_hashes.iter().enumerate() {
            if !self.bitmap.is_set(chunk_id as u64)? && *hash != [0u8; HASH_LEN] {
                return Err(QsyncError::Checkpoint(format!(
                    "uncommitted chunk {chunk_id} has a non-zero hash"
                )));
            }
        }
        Ok(())
    }

    /// Length of the snapshot prefix (header + bitmap + hashes + checksum).
    pub fn snapshot_len(&self) -> Result<usize> {
        Ok(self.snapshot_parts()?.2)
    }

    fn snapshot_parts(&self) -> Result<(u32, u32, usize)> {
        let bitmap_len = u32::try_from(self.bitmap.as_bytes().len())
            .map_err(|_| QsyncError::Checkpoint("bitmap is too large for meta".into()))?;
        let hashes_len = self
            .chunk_hashes
            .len()
            .checked_mul(HASH_LEN)
            .ok_or_else(|| QsyncError::Checkpoint("chunk hash section is too large".into()))?;
        let hashes_len = u32::try_from(hashes_len)
            .map_err(|_| QsyncError::Checkpoint("chunk hash section is too large".into()))?;
        let total_len = META_HEADER_LEN
            .checked_add(bitmap_len as usize)
            .and_then(|len| len.checked_add(hashes_len as usize))
            .and_then(|len| len.checked_add(META_CHECKSUM_LEN))
            .ok_or_else(|| QsyncError::Checkpoint("meta is too large".into()))?;
        Ok((bitmap_len, hashes_len, total_len))
    }

    /// Serialize to the current on-disk format (v2 snapshot with no journal).
    pub fn encode(&self) -> Result<Vec<u8>> {
        self.encode_snapshot(META_VERSION_V2)
    }

    /// Serialize to the legacy v1 layout for compatibility tests and fixtures.
    pub fn encode_v1(&self) -> Result<Vec<u8>> {
        self.encode_snapshot(META_VERSION_V1)
    }

    /// Serialize a snapshot prefix. The trailing checksum covers every
    /// snapshot byte before it and never covers a journal.
    fn encode_snapshot(&self, version: u32) -> Result<Vec<u8>> {
        self.validate()?;

        let (bitmap_len, hashes_len, total_len) = self.snapshot_parts()?;
        let mut out = vec![0u8; total_len];

        out[0..8].copy_from_slice(&META_MAGIC);
        write_u32(&mut out, 8, version);
        out[12..28].copy_from_slice(&self.transfer_id);
        write_u64(&mut out, 28, self.file_size);
        write_u32(&mut out, 36, self.chunk_size);
        write_u64(&mut out, 40, self.chunk_count);
        write_u64(&mut out, 48, self.source.size);
        write_i64(&mut out, 56, self.source.mtime_ns);
        write_u64(&mut out, 64, self.source.ino);
        write_u64(&mut out, 72, self.source.dev);
        write_u32(&mut out, 80, bitmap_len);
        write_u32(&mut out, 84, hashes_len);

        let bitmap = self.bitmap.as_bytes();
        let bitmap_start = META_HEADER_LEN;
        out[bitmap_start..bitmap_start + bitmap.len()].copy_from_slice(bitmap);

        let hashes_start = bitmap_start + bitmap.len();
        for (index, hash) in self.chunk_hashes.iter().enumerate() {
            let start = hashes_start + index * HASH_LEN;
            out[start..start + HASH_LEN].copy_from_slice(hash);
        }

        let checksum_start = total_len - META_CHECKSUM_LEN;
        let checksum = blake3::hash(&out[..checksum_start]);
        out[checksum_start..].copy_from_slice(checksum.as_bytes());
        Ok(out)
    }

    /// Decode a v1 or v2 meta file. For v2, valid journal records are replayed
    /// and a damaged tail record is ignored (the caller can truncate to
    /// `valid_end`).
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        Ok(Self::decode_file(bytes)?.meta)
    }

    /// Decode a v1 or v2 meta file and return journal recovery details.
    pub fn decode_file(bytes: &[u8]) -> Result<DecodedMetaFile> {
        if bytes.len() < META_HEADER_LEN + META_CHECKSUM_LEN {
            return Err(QsyncError::Checkpoint("meta file is too short".into()));
        }
        if bytes[0..8] != META_MAGIC {
            return Err(QsyncError::Checkpoint("meta magic mismatch".into()));
        }
        let version = read_u32(bytes, 8);
        match version {
            META_VERSION_V1 => {
                let meta = Self::decode_v1_snapshot(bytes)?;
                Ok(DecodedMetaFile {
                    meta,
                    version,
                    snapshot_len: bytes.len(),
                    journal_len: 0,
                    next_seq: 1,
                    valid_end: bytes.len(),
                    truncated_tail: false,
                })
            }
            META_VERSION_V2 => Self::decode_v2_file(bytes),
            _ => Err(QsyncError::Checkpoint(format!(
                "unsupported meta version {version}, supported versions are {META_VERSION_V1} and {META_VERSION_V2}"
            ))),
        }
    }

    /// Strict legacy v1 decoder. It rejects v2 files rather than ignoring a
    /// journal, matching how old clients refuse newer metadata.
    pub fn decode_v1(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < META_HEADER_LEN + META_CHECKSUM_LEN {
            return Err(QsyncError::Checkpoint("meta file is too short".into()));
        }
        if bytes[0..8] != META_MAGIC {
            return Err(QsyncError::Checkpoint("meta magic mismatch".into()));
        }
        let version = read_u32(bytes, 8);
        if version != META_VERSION_V1 {
            return Err(QsyncError::Checkpoint(format!(
                "unsupported meta version {version}, expected {META_VERSION_V1}"
            )));
        }
        Self::decode_v1_snapshot(bytes)
    }

    fn decode_v1_snapshot(bytes: &[u8]) -> Result<Self> {
        let (meta, snapshot_len) = decode_snapshot(bytes)?;
        if snapshot_len != bytes.len() {
            return Err(QsyncError::Checkpoint(format!(
                "meta length is {}, expected {snapshot_len} from header fields",
                bytes.len()
            )));
        }
        Ok(meta)
    }

    fn decode_v2_file(bytes: &[u8]) -> Result<DecodedMetaFile> {
        let (mut meta, snapshot_len) = decode_snapshot(bytes)?;
        let mut offset = snapshot_len;
        let mut valid_end = snapshot_len;
        let mut last_seq = 0u64;
        let mut records_applied = false;
        while offset < bytes.len() {
            match parse_journal_record(&bytes[offset..]) {
                Ok(record) => {
                    let expected_seq = last_seq.checked_add(1).ok_or_else(|| {
                        QsyncError::Checkpoint("journal sequence overflow".into())
                    })?;
                    if let Err(err) = apply_journal_record(&mut meta, &record, expected_seq) {
                        return Err(QsyncError::Checkpoint(format!(
                            "corrupt journal record at offset {offset}: {err}"
                        )));
                    }
                    last_seq = record.seq;
                    offset = offset.checked_add(record.record_len).ok_or_else(|| {
                        QsyncError::Checkpoint("journal record offset overflow".into())
                    })?;
                    valid_end = offset;
                    records_applied = true;
                }
                Err(RecordParseError::Malformed(message)) => {
                    if has_valid_journal_record_after(bytes, offset + 1) {
                        return Err(QsyncError::Checkpoint(format!(
                            "corrupt journal record at offset {offset}: {message}; later valid journal record exists"
                        )));
                    }
                    if records_applied {
                        meta.validate()?;
                    }
                    let next_seq = last_seq.checked_add(1).ok_or_else(|| {
                        QsyncError::Checkpoint("journal sequence overflow".into())
                    })?;
                    return Ok(DecodedMetaFile {
                        meta,
                        version: META_VERSION_V2,
                        snapshot_len,
                        journal_len: valid_end - snapshot_len,
                        next_seq,
                        valid_end,
                        truncated_tail: valid_end < bytes.len(),
                    });
                }
                Err(RecordParseError::Corrupt(message)) => {
                    return Err(QsyncError::Checkpoint(format!(
                        "corrupt journal record at offset {offset}: {message}"
                    )));
                }
            }
        }
        if records_applied {
            meta.validate()?;
        }
        let next_seq = last_seq
            .checked_add(1)
            .ok_or_else(|| QsyncError::Checkpoint("journal sequence overflow".into()))?;
        Ok(DecodedMetaFile {
            meta,
            version: META_VERSION_V2,
            snapshot_len,
            journal_len: valid_end - snapshot_len,
            next_seq,
            valid_end,
            truncated_tail: false,
        })
    }
}

fn decode_snapshot(bytes: &[u8]) -> Result<(TransferMeta, usize)> {
    if bytes.len() < META_HEADER_LEN + META_CHECKSUM_LEN {
        return Err(QsyncError::Checkpoint("meta file is too short".into()));
    }
    if bytes[0..8] != META_MAGIC {
        return Err(QsyncError::Checkpoint("meta magic mismatch".into()));
    }

    let bitmap_len = read_u32(bytes, 80) as usize;
    let hashes_len = read_u32(bytes, 84) as usize;
    if hashes_len % HASH_LEN != 0 {
        return Err(QsyncError::Checkpoint(
            "meta chunk hash section is not a multiple of 32 bytes".into(),
        ));
    }
    let snapshot_len = META_HEADER_LEN
        .checked_add(bitmap_len)
        .and_then(|len| len.checked_add(hashes_len))
        .and_then(|len| len.checked_add(META_CHECKSUM_LEN))
        .ok_or_else(|| QsyncError::Checkpoint("meta length fields overflow".into()))?;
    if snapshot_len > bytes.len() {
        return Err(QsyncError::Checkpoint(format!(
            "meta snapshot length is {snapshot_len}, file length is {}",
            bytes.len()
        )));
    }

    let checksum_start = snapshot_len - META_CHECKSUM_LEN;
    let checksum = blake3::hash(&bytes[..checksum_start]);
    if checksum.as_bytes() != &bytes[checksum_start..snapshot_len] {
        return Err(QsyncError::Checkpoint("meta checksum mismatch".into()));
    }

    let transfer_id = bytes[12..28]
        .try_into()
        .expect("transfer_id slice has fixed length");
    let file_size = read_u64(bytes, 28);
    let chunk_size = read_u32(bytes, 36);
    let chunk_count = read_u64(bytes, 40);
    let source = SourceIdentity {
        size: read_u64(bytes, 48),
        mtime_ns: read_i64(bytes, 56),
        ino: read_u64(bytes, 64),
        dev: read_u64(bytes, 72),
    };

    let bitmap_start = META_HEADER_LEN;
    let bitmap_end = bitmap_start + bitmap_len;
    let bitmap = Bitmap::from_bytes(chunk_count, bytes[bitmap_start..bitmap_end].to_vec())?;

    let mut chunk_hashes = Vec::with_capacity(hashes_len / HASH_LEN);
    for index in 0..hashes_len / HASH_LEN {
        let start = bitmap_end + index * HASH_LEN;
        chunk_hashes.push(
            bytes[start..start + HASH_LEN]
                .try_into()
                .expect("chunk hash slice has fixed length"),
        );
    }

    let meta = TransferMeta {
        transfer_id,
        file_size,
        chunk_size,
        chunk_count,
        source,
        bitmap,
        chunk_hashes,
    };
    meta.validate()?;
    Ok((meta, snapshot_len))
}

struct ParsedJournalRecord<'a> {
    seq: u64,
    record_len: usize,
    entries: &'a [u8],
}

enum RecordParseError {
    /// Structurally invalid or checksum-mismatched bytes. A trailing record in
    /// this state can be discarded as an interrupted append.
    Malformed(String),
    /// The checksum is valid but the record violates the format or history
    /// invariants (version/flags/reserved/length/sequence/content).
    Corrupt(String),
}

/// Byte length of one journal record with `chunk_count` entries.
pub fn journal_record_len(chunk_count: usize) -> Result<usize> {
    if chunk_count == 0 {
        return Err(QsyncError::Checkpoint(
            "journal record requires at least one chunk".into(),
        ));
    }
    if chunk_count > u32::MAX as usize {
        return Err(QsyncError::Checkpoint(
            "journal record has too many chunks".into(),
        ));
    }
    let record_len = chunk_count
        .checked_mul(JOURNAL_ENTRY_LEN)
        .and_then(|len| JOURNAL_RECORD_OVERHEAD.checked_add(len))
        .ok_or_else(|| QsyncError::Checkpoint("journal record is too large".into()))?;
    u32::try_from(record_len)
        .map_err(|_| QsyncError::Checkpoint("journal record is too large".into()))?;
    Ok(record_len)
}

/// Encode one append-only journal record.
pub fn encode_journal_record(seq: u64, entries: &[JournalEntry]) -> Result<Vec<u8>> {
    let record_len = journal_record_len(entries.len())?;
    let chunk_count = u32::try_from(entries.len())
        .map_err(|_| QsyncError::Checkpoint("journal record has too many chunks".into()))?;
    let record_len_u32 = u32::try_from(record_len)
        .map_err(|_| QsyncError::Checkpoint("journal record is too large".into()))?;

    let mut out = vec![0u8; record_len];
    out[0..4].copy_from_slice(&JOURNAL_MAGIC);
    write_u16(&mut out, 4, JOURNAL_VERSION);
    write_u16(&mut out, 6, 0);
    write_u32(&mut out, 8, record_len_u32);
    write_u64(&mut out, 12, seq);
    write_u32(&mut out, 20, chunk_count);
    write_u64(&mut out, 24, 0);

    for (index, entry) in entries.iter().enumerate() {
        let start = JOURNAL_HEADER_LEN + index * JOURNAL_ENTRY_LEN;
        out[start..start + 8].copy_from_slice(&entry.chunk_id.to_be_bytes());
        out[start + 8..start + JOURNAL_ENTRY_LEN].copy_from_slice(&entry.hash);
    }

    let checksum_start = record_len - META_CHECKSUM_LEN;
    let checksum = blake3::hash(&out[..checksum_start]);
    out[checksum_start..].copy_from_slice(checksum.as_bytes());
    Ok(out)
}

fn parse_journal_record(
    bytes: &[u8],
) -> std::result::Result<ParsedJournalRecord<'_>, RecordParseError> {
    if bytes.len() < JOURNAL_HEADER_LEN {
        return Err(RecordParseError::Malformed(
            "truncated journal record header".into(),
        ));
    }
    if bytes[0..4] != JOURNAL_MAGIC {
        return Err(RecordParseError::Malformed("journal magic mismatch".into()));
    }
    let record_len = read_u32(bytes, 8) as usize;
    if record_len < JOURNAL_RECORD_OVERHEAD || record_len > bytes.len() {
        return Err(RecordParseError::Malformed(format!(
            "journal record length {record_len} is out of range"
        )));
    }
    let record = &bytes[..record_len];
    let checksum_start = record_len - META_CHECKSUM_LEN;
    let checksum = blake3::hash(&record[..checksum_start]);
    if checksum.as_bytes() != &record[checksum_start..] {
        return Err(RecordParseError::Malformed(
            "journal record checksum mismatch".into(),
        ));
    }

    let journal_version = u16::from_be_bytes([record[4], record[5]]);
    let flags = u16::from_be_bytes([record[6], record[7]]);
    let seq = read_u64(record, 12);
    let chunk_count = read_u32(record, 20) as usize;
    let reserved = read_u64(record, 24);
    if journal_version != JOURNAL_VERSION {
        return Err(RecordParseError::Corrupt(format!(
            "unsupported journal version {journal_version}"
        )));
    }
    if flags != 0 {
        return Err(RecordParseError::Corrupt(format!(
            "journal flags must be zero, got {flags}"
        )));
    }
    if reserved != 0 {
        return Err(RecordParseError::Corrupt(
            "journal reserved field must be zero".into(),
        ));
    }
    if chunk_count == 0 {
        return Err(RecordParseError::Corrupt(
            "journal record has zero chunks".into(),
        ));
    }
    let expected_len = journal_record_len(chunk_count)
        .map_err(|err| RecordParseError::Corrupt(format!("invalid journal record: {err}")))?;
    if record_len != expected_len {
        return Err(RecordParseError::Corrupt(format!(
            "journal record length {record_len} does not match {chunk_count} chunks (expected {expected_len})"
        )));
    }
    let entries_end = record_len - META_CHECKSUM_LEN;
    Ok(ParsedJournalRecord {
        seq,
        record_len,
        entries: &record[JOURNAL_HEADER_LEN..entries_end],
    })
}

fn apply_journal_record(
    meta: &mut TransferMeta,
    record: &ParsedJournalRecord<'_>,
    expected_seq: u64,
) -> Result<()> {
    if record.seq != expected_seq {
        return Err(QsyncError::Checkpoint(format!(
            "journal sequence {} does not match expected {expected_seq}",
            record.seq
        )));
    }
    let mut seen = HashSet::with_capacity(record.entries.len() / JOURNAL_ENTRY_LEN);
    for entry in record.entries.chunks_exact(JOURNAL_ENTRY_LEN) {
        let chunk_id = u64::from_be_bytes(
            entry[0..8]
                .try_into()
                .expect("journal chunk id slice has fixed length"),
        );
        let hash: [u8; HASH_LEN] = entry[8..JOURNAL_ENTRY_LEN]
            .try_into()
            .expect("journal hash slice has fixed length");
        if chunk_id >= meta.chunk_count {
            return Err(QsyncError::Checkpoint(format!(
                "journal chunk id {chunk_id} is out of range for {} chunks",
                meta.chunk_count
            )));
        }
        if !seen.insert(chunk_id) {
            return Err(QsyncError::Checkpoint(format!(
                "journal record contains duplicate chunk id {chunk_id}"
            )));
        }
        if meta.bitmap.is_set(chunk_id)? {
            let existing = meta
                .chunk_hashes
                .get(chunk_id as usize)
                .ok_or_else(|| QsyncError::Checkpoint("chunk hash table is too short".into()))?;
            if *existing != hash {
                return Err(QsyncError::Checkpoint(format!(
                    "journal chunk {chunk_id} hash conflicts with committed hash"
                )));
            }
        } else {
            meta.set_chunk_committed(chunk_id, hash)?;
        }
    }
    Ok(())
}

fn has_valid_journal_record_after(bytes: &[u8], start: usize) -> bool {
    let mut pos = start;
    while pos < bytes.len() {
        let Some(end) = pos.checked_add(JOURNAL_MAGIC.len()) else {
            break;
        };
        if end > bytes.len() {
            break;
        }
        if bytes[pos..end] == JOURNAL_MAGIC && parse_journal_record(&bytes[pos..]).is_ok() {
            return true;
        }
        pos += 1;
    }
    false
}

fn hash_count(chunk_count: u64) -> Result<usize> {
    let count = usize::try_from(chunk_count)
        .map_err(|_| QsyncError::Checkpoint("chunk_count is too large".into()))?;
    let bytes = count
        .checked_mul(HASH_LEN)
        .ok_or_else(|| QsyncError::Checkpoint("chunk hash section is too large".into()))?;
    if bytes > u32::MAX as usize {
        return Err(QsyncError::Checkpoint(
            "chunk hash section is too large for the meta format".into(),
        ));
    }
    Ok(count)
}

fn write_u16(out: &mut [u8], offset: usize, value: u16) {
    out[offset..offset + 2].copy_from_slice(&value.to_be_bytes());
}

fn write_u32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
}

fn write_u64(out: &mut [u8], offset: usize, value: u64) {
    out[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

fn write_i64(out: &mut [u8], offset: usize, value: i64) {
    out[offset..offset + 8].copy_from_slice(&value.to_be_bytes());
}

fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_be_bytes(
        bytes[offset..offset + 4]
            .try_into()
            .expect("meta field has fixed length"),
    )
}

fn read_u64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_be_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("meta field has fixed length"),
    )
}

fn read_i64(bytes: &[u8], offset: usize) -> i64 {
    i64::from_be_bytes(
        bytes[offset..offset + 8]
            .try_into()
            .expect("meta field has fixed length"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn transfer_id() -> [u8; 16] {
        *b"0123456789abcdef"
    }

    fn source() -> SourceIdentity {
        SourceIdentity {
            size: 100,
            mtime_ns: 1_700_000_000_123_456_789,
            ino: 42,
            dev: 7,
        }
    }

    fn sample_meta() -> TransferMeta {
        let plan = ChunkPlan::new(100, 16).unwrap();
        let mut meta = TransferMeta::new(transfer_id(), plan, source()).unwrap();
        meta.set_chunk_committed(0, [1u8; HASH_LEN]).unwrap();
        meta.set_chunk_committed(6, [6u8; HASH_LEN]).unwrap();
        meta
    }

    fn entries(items: &[(u64, u8)]) -> Vec<JournalEntry> {
        items
            .iter()
            .map(|&(chunk_id, fill)| JournalEntry {
                chunk_id,
                hash: [fill; HASH_LEN],
            })
            .collect()
    }

    fn snapshot_with_records(meta: &TransferMeta, records: &[Vec<u8>]) -> Vec<u8> {
        let mut bytes = meta.encode().unwrap();
        for record in records {
            bytes.extend_from_slice(record);
        }
        bytes
    }

    fn resign_record(record: &mut [u8]) {
        let checksum_start = record.len() - META_CHECKSUM_LEN;
        let checksum = blake3::hash(&record[..checksum_start]);
        record[checksum_start..].copy_from_slice(checksum.as_bytes());
    }

    #[test]
    fn header_layout_and_roundtrip() {
        let meta = sample_meta();
        let bytes = meta.encode().unwrap();

        assert_eq!(&bytes[0..8], b"QSYNMETA");
        assert_eq!(read_u32(&bytes, 8), META_VERSION);
        assert_eq!(read_u32(&bytes, 8), META_VERSION_V2);
        assert_eq!(&bytes[12..28], &transfer_id());
        assert_eq!(read_u64(&bytes, 28), 100);
        assert_eq!(read_u32(&bytes, 36), 16);
        assert_eq!(read_u64(&bytes, 40), 7);
        assert_eq!(read_u64(&bytes, 48), 100);
        assert_eq!(read_i64(&bytes, 56), source().mtime_ns);
        assert_eq!(read_u64(&bytes, 64), 42);
        assert_eq!(read_u64(&bytes, 72), 7);
        assert_eq!(read_u32(&bytes, 80), 1);
        assert_eq!(read_u32(&bytes, 84), 7 * 32);
        assert_eq!(
            bytes.len(),
            META_HEADER_LEN + 1 + 7 * HASH_LEN + META_CHECKSUM_LEN
        );
        assert_eq!(bytes.len(), meta.snapshot_len().unwrap());

        let decoded = TransferMeta::decode(&bytes).unwrap();
        assert_eq!(decoded, meta);
        assert!(decoded.is_chunk_committed(0).unwrap());
        assert!(!decoded.is_chunk_committed(1).unwrap());
        assert!(!decoded.is_complete());
        assert_eq!(decoded.completed_chunks(), 2);
    }

    #[test]
    fn legacy_v1_roundtrip_and_strict_decode() {
        let meta = sample_meta();
        let v1 = meta.encode_v1().unwrap();
        assert_eq!(read_u32(&v1, 8), META_VERSION_V1);
        assert_eq!(v1.len(), meta.snapshot_len().unwrap());
        assert_eq!(TransferMeta::decode_v1(&v1).unwrap(), meta);
        assert_eq!(TransferMeta::decode(&v1).unwrap(), meta);
        let decoded = TransferMeta::decode_file(&v1).unwrap();
        assert_eq!(decoded.version, META_VERSION_V1);
        assert_eq!(decoded.journal_len, 0);
        assert!(!decoded.truncated_tail);

        let v2 = meta.encode().unwrap();
        let err = TransferMeta::decode_v1(&v2).unwrap_err().to_string();
        assert!(err.contains("unsupported meta version"), "{err}");
    }

    #[test]
    fn empty_file_meta_roundtrips() {
        let plan = ChunkPlan::new(0, 16).unwrap();
        let meta = TransferMeta::new(
            transfer_id(),
            plan,
            SourceIdentity {
                size: 0,
                ..source()
            },
        )
        .unwrap();
        let bytes = meta.encode().unwrap();
        assert_eq!(bytes.len(), META_HEADER_LEN + META_CHECKSUM_LEN);
        let decoded = TransferMeta::decode(&bytes).unwrap();
        assert_eq!(decoded, meta);
        assert!(decoded.is_complete());
    }

    #[test]
    fn out_of_range_chunk_is_rejected() {
        let mut meta = sample_meta();
        assert!(meta.set_chunk_committed(7, [7u8; HASH_LEN]).is_err());
        assert!(meta.is_chunk_committed(7).is_err());
    }

    #[test]
    fn bad_magic_version_and_truncation_are_rejected() {
        let bytes = sample_meta().encode().unwrap();

        let mut bad = bytes.clone();
        bad[0] = b'X';
        assert!(TransferMeta::decode(&bad).is_err());

        let mut bad = bytes.clone();
        bad[11] = 3;
        let err = TransferMeta::decode(&bad).unwrap_err().to_string();
        assert!(err.contains("unsupported meta version 3"), "{err}");

        assert!(TransferMeta::decode(&bytes[..bytes.len() - 1]).is_err());
    }

    #[test]
    fn checksum_corruption_is_rejected() {
        let bytes = sample_meta().encode().unwrap();

        let mut bad = bytes.clone();
        bad[20] ^= 0x01;
        assert!(TransferMeta::decode(&bad).is_err());

        let mut bad = bytes;
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        assert!(TransferMeta::decode(&bad).is_err());
    }

    #[test]
    fn inconsistent_length_fields_are_rejected() {
        let bytes = sample_meta().encode().unwrap();

        let mut bad = bytes.clone();
        bad[80..84].copy_from_slice(&9u32.to_be_bytes());
        assert!(TransferMeta::decode(&bad).is_err());

        let mut meta = sample_meta();
        meta.chunk_hashes.pop();
        assert!(meta.encode().is_err());
    }

    #[test]
    fn uncommitted_chunk_hashes_must_be_zero() {
        let plan = ChunkPlan::new(100, 16).unwrap();
        let mut meta = TransferMeta::new(transfer_id(), plan, source()).unwrap();
        meta.chunk_hashes[0] = [0xAA; HASH_LEN];
        assert!(meta.encode().is_err());
    }

    #[test]
    fn v2_journal_replays_incremental_records() {
        let meta = sample_meta();
        let rec1 = encode_journal_record(1, &entries(&[(1, 11), (2, 12)])).unwrap();
        let rec2 = encode_journal_record(2, &entries(&[(3, 13)])).unwrap();
        let bytes = snapshot_with_records(&meta, &[rec1.clone(), rec2.clone()]);

        let decoded = TransferMeta::decode_file(&bytes).unwrap();
        assert_eq!(decoded.version, META_VERSION_V2);
        assert_eq!(decoded.snapshot_len, meta.snapshot_len().unwrap());
        assert_eq!(decoded.journal_len, rec1.len() + rec2.len());
        assert_eq!(decoded.valid_end, bytes.len());
        assert_eq!(decoded.next_seq, 3);
        assert!(!decoded.truncated_tail);
        for id in [0, 1, 2, 3, 6] {
            assert!(decoded.meta.is_chunk_committed(id).unwrap());
        }
        for id in [4, 5] {
            assert!(!decoded.meta.is_chunk_committed(id).unwrap());
        }
        assert_eq!(decoded.meta.chunk_hashes[1], [11u8; HASH_LEN]);
        assert_eq!(decoded.meta.chunk_hashes[2], [12u8; HASH_LEN]);
        assert_eq!(decoded.meta.chunk_hashes[3], [13u8; HASH_LEN]);
        assert_eq!(TransferMeta::decode(&bytes).unwrap(), decoded.meta);
    }

    #[test]
    fn journal_idempotent_replay_conflict_and_entry_errors() {
        let meta = sample_meta();

        // Replaying an already committed chunk with the same hash is
        // idempotent; a new chunk in the same record still applies.
        let idempotent = encode_journal_record(1, &entries(&[(0, 1), (3, 13)])).unwrap();
        let bytes = snapshot_with_records(&meta, &[idempotent]);
        let decoded = TransferMeta::decode(&bytes).unwrap();
        assert!(decoded.is_chunk_committed(0).unwrap());
        assert_eq!(decoded.chunk_hashes[0], [1u8; HASH_LEN]);
        assert!(decoded.is_chunk_committed(3).unwrap());

        let conflict = encode_journal_record(1, &entries(&[(0, 2)])).unwrap();
        assert!(TransferMeta::decode(&snapshot_with_records(&meta, &[conflict])).is_err());

        let duplicate = encode_journal_record(1, &entries(&[(4, 14), (4, 15)])).unwrap();
        assert!(TransferMeta::decode(&snapshot_with_records(&meta, &[duplicate])).is_err());

        let out_of_range = encode_journal_record(1, &entries(&[(7, 17)])).unwrap();
        assert!(TransferMeta::decode(&snapshot_with_records(&meta, &[out_of_range])).is_err());

        let bad_seq = encode_journal_record(2, &entries(&[(4, 14)])).unwrap();
        assert!(TransferMeta::decode(&snapshot_with_records(&meta, &[bad_seq])).is_err());
    }

    #[test]
    fn journal_record_format_errors_are_detected() {
        let meta = sample_meta();
        let valid = encode_journal_record(1, &entries(&[(4, 14)])).unwrap();
        assert_eq!(valid.len(), JOURNAL_RECORD_OVERHEAD + JOURNAL_ENTRY_LEN);
        assert!(parse_journal_record(&valid).is_ok());

        let mut bad = valid.clone();
        bad[0] = b'X';
        assert!(matches!(
            parse_journal_record(&bad),
            Err(RecordParseError::Malformed(_))
        ));

        let mut bad = valid.clone();
        let last = bad.len() - 1;
        bad[last] ^= 0x01;
        assert!(matches!(
            parse_journal_record(&bad),
            Err(RecordParseError::Malformed(_))
        ));

        let mut bad = valid.clone();
        bad[4..6].copy_from_slice(&2u16.to_be_bytes());
        resign_record(&mut bad);
        assert!(matches!(
            parse_journal_record(&bad),
            Err(RecordParseError::Corrupt(_))
        ));
        assert!(TransferMeta::decode(&snapshot_with_records(&meta, &[bad])).is_err());

        let mut bad = valid.clone();
        bad[6..8].copy_from_slice(&1u16.to_be_bytes());
        resign_record(&mut bad);
        assert!(matches!(
            parse_journal_record(&bad),
            Err(RecordParseError::Corrupt(_))
        ));

        let mut bad = valid.clone();
        bad[20..24].copy_from_slice(&0u32.to_be_bytes());
        resign_record(&mut bad);
        assert!(matches!(
            parse_journal_record(&bad),
            Err(RecordParseError::Corrupt(_))
        ));

        let mut bad = valid.clone();
        bad[24..32].copy_from_slice(&1u64.to_be_bytes());
        resign_record(&mut bad);
        assert!(matches!(
            parse_journal_record(&bad),
            Err(RecordParseError::Corrupt(_))
        ));

        let mut bad = valid;
        // Claim two entries while keeping a one-entry record length.
        bad[20..24].copy_from_slice(&2u32.to_be_bytes());
        resign_record(&mut bad);
        assert!(matches!(
            parse_journal_record(&bad),
            Err(RecordParseError::Corrupt(_))
        ));
    }

    #[test]
    fn journal_tail_truncation_recovers_every_byte_boundary() {
        let meta = sample_meta();
        let snapshot_len = meta.snapshot_len().unwrap();
        let rec1 = encode_journal_record(1, &entries(&[(1, 11), (2, 12)])).unwrap();
        let rec2 = encode_journal_record(2, &entries(&[(3, 13)])).unwrap();
        let full = snapshot_with_records(&meta, &[rec1.clone(), rec2.clone()]);
        let first_end = snapshot_len + rec1.len();

        for cut in snapshot_len..=full.len() {
            let decoded = TransferMeta::decode_file(&full[..cut]).unwrap();
            if cut < first_end {
                assert_eq!(decoded.valid_end, snapshot_len, "cut={cut}");
                assert_eq!(decoded.journal_len, 0, "cut={cut}");
                assert_eq!(decoded.next_seq, 1, "cut={cut}");
                assert_eq!(decoded.meta, meta, "cut={cut}");
            } else if cut == full.len() {
                assert_eq!(decoded.valid_end, full.len(), "cut={cut}");
                assert_eq!(decoded.journal_len, rec1.len() + rec2.len(), "cut={cut}");
                assert_eq!(decoded.next_seq, 3, "cut={cut}");
                assert!(decoded.meta.is_chunk_committed(3).unwrap());
            } else {
                assert_eq!(decoded.valid_end, first_end, "cut={cut}");
                assert_eq!(decoded.journal_len, rec1.len(), "cut={cut}");
                assert_eq!(decoded.next_seq, 2, "cut={cut}");
                assert!(decoded.meta.is_chunk_committed(1).unwrap());
                assert!(decoded.meta.is_chunk_committed(2).unwrap());
                assert!(!decoded.meta.is_chunk_committed(3).unwrap());
            }
            assert_eq!(
                decoded.truncated_tail,
                cut != decoded.valid_end,
                "cut={cut}"
            );
        }

        let mut with_zero_tail = full.clone();
        with_zero_tail.extend_from_slice(&[0u8; 64]);
        let decoded = TransferMeta::decode_file(&with_zero_tail).unwrap();
        assert_eq!(decoded.valid_end, full.len());
        assert!(decoded.truncated_tail);
        assert!(decoded.meta.is_chunk_committed(3).unwrap());

        let mut with_garbage_tail = full;
        with_garbage_tail.extend_from_slice(b"QSNJ-not-a-valid-record");
        let decoded = TransferMeta::decode_file(&with_garbage_tail).unwrap();
        assert_eq!(
            decoded.valid_end,
            decoded.snapshot_len + rec1.len() + rec2.len()
        );
        assert!(decoded.truncated_tail);
    }

    #[test]
    fn journal_middle_corruption_with_later_records_is_rejected() {
        let meta = sample_meta();
        let rec1 = encode_journal_record(1, &entries(&[(1, 11)])).unwrap();
        let rec2 = encode_journal_record(2, &entries(&[(2, 12)])).unwrap();
        let rec3 = encode_journal_record(3, &entries(&[(3, 13)])).unwrap();
        let snapshot_len = meta.snapshot_len().unwrap();

        let mut bytes = snapshot_with_records(&meta, &[rec1.clone(), rec2.clone(), rec3.clone()]);
        let last = snapshot_len + rec1.len() - 1;
        bytes[last] ^= 0x01;
        let err = TransferMeta::decode_file(&bytes).unwrap_err().to_string();
        assert!(err.contains("later valid journal record exists"), "{err}");

        let mut bytes = snapshot_with_records(&meta, &[rec1.clone(), rec2.clone(), rec3.clone()]);
        bytes[snapshot_len] = b'X';
        let err = TransferMeta::decode_file(&bytes).unwrap_err().to_string();
        assert!(err.contains("later valid journal record exists"), "{err}");

        // Corruption confined to the final record truncates to the previous
        // valid prefix instead of failing recovery.
        let mut bytes = snapshot_with_records(&meta, &[rec1.clone(), rec2.clone(), rec3]);
        let rec3_start = snapshot_len + rec1.len() + rec2.len();
        bytes[rec3_start + JOURNAL_HEADER_LEN] ^= 0x01;
        let decoded = TransferMeta::decode_file(&bytes).unwrap();
        assert_eq!(decoded.valid_end, rec3_start);
        assert_eq!(decoded.next_seq, 3);
        assert!(decoded.truncated_tail);
        assert!(decoded.meta.is_chunk_committed(1).unwrap());
        assert!(decoded.meta.is_chunk_committed(2).unwrap());
        assert!(!decoded.meta.is_chunk_committed(3).unwrap());
    }

    #[test]
    fn journal_record_write_sizes_scale_with_batch_not_snapshot() {
        assert_eq!(journal_record_len(1).unwrap(), 104);
        assert_eq!(journal_record_len(8).unwrap(), 384);
        assert_eq!(journal_record_len(128).unwrap(), 5184);
        assert!(journal_record_len(0).is_err());
        for count in [1usize, 8, 128] {
            let items: Vec<(u64, u8)> =
                (0..count as u64).map(|id| (id, (id % 251) as u8)).collect();
            let record = encode_journal_record(1, &entries(&items)).unwrap();
            assert_eq!(
                record.len(),
                JOURNAL_RECORD_OVERHEAD + count * JOURNAL_ENTRY_LEN
            );
            assert_eq!(record.len(), journal_record_len(count).unwrap());
        }

        let size = 4u64 * 1024 * 1024 * 1024 * 1024;
        let plan = ChunkPlan::new(size, 16 * 1024 * 1024).unwrap();
        let meta =
            TransferMeta::new(transfer_id(), plan, SourceIdentity { size, ..source() }).unwrap();
        assert_eq!(meta.chunk_count, 262_144);
        let snapshot_len = meta.snapshot_len().unwrap();
        assert_eq!(snapshot_len, 8_421_496);
        assert_eq!(meta.encode().unwrap().len(), snapshot_len);
        let one_chunk_record = journal_record_len(1).unwrap();
        assert!(one_chunk_record * 1000 < snapshot_len);
        assert!((snapshot_len / 2) / one_chunk_record > 40_000);
    }

    #[test]
    fn source_identity_captures_metadata() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "qsync-meta-source-{}-{nanos}.bin",
            std::process::id()
        ));
        std::fs::write(&path, b"source").unwrap();
        let metadata = std::fs::metadata(&path).unwrap();
        let identity = SourceIdentity::from_metadata(&metadata).unwrap();
        assert_eq!(identity.size, 6);
        assert_eq!(identity.ino, metadata.ino());
        assert_eq!(identity.dev, metadata.dev());
        std::fs::remove_file(&path).ok();
    }
}
