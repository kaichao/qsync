//! Sender-side data plane: authenticate each TCP connection, send chunk frames
//! from the shared scheduler and wait for ACK_COMMIT.

use std::fs::File;
use std::io::{BufReader, Read, Write};
use std::net::TcpStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use blake3::hazmat::HasherExt;

use super::rate_limit::RateLimiter;
use super::stream::{CloseHook, DataStream, StreamWrite};
use crate::buffer::FrameBuffer;
use crate::checkpoint::{Bitmap, SourceIdentity};
use crate::checksum;
use crate::chunk::{Chunk, ChunkPlan};
use crate::config::{
    CHUNK_SIZE_ALIGNMENT, DEFAULT_READ_BUFFER_SIZE, MAX_CHUNK_SIZE, MAX_PARALLEL, MIN_CHUNK_SIZE,
    MIN_PARALLEL,
};
use crate::error::{QsyncError, Result};
use crate::fileio::read_exact_at;
use crate::protocol::control::{TOKEN_BYTES, TRANSFER_ID_BYTES};
use crate::protocol::frame::{self, FrameHeader, FrameReader, FrameType, MAX_FRAME_PAYLOAD};
use crate::scheduler::ChunkScheduler;
use crate::summary::Blake3Summary;

const FRAME_SIZE: usize = MAX_FRAME_PAYLOAD;
const MAX_INFLIGHT: usize = 64;

#[derive(Debug, Clone)]
pub struct SenderOptions {
    pub source: PathBuf,
    pub expected_source: SourceIdentity,
    pub chunk_size: u32,
    pub parallel: usize,
    pub inflight: usize,
    pub resume_bitmap: Bitmap,
    pub transfer_id: [u8; TRANSFER_ID_BYTES],
    pub token: [u8; TOKEN_BYTES],
    pub progress: Option<Arc<Progress>>,
    pub blake3: bool,
    pub bw_limit: Option<u64>,
}

#[derive(Debug, Default)]
pub struct Progress {
    bytes: AtomicU64,
}

impl Progress {
    pub fn add(&self, bytes: u64) {
        self.bytes.fetch_add(bytes, Ordering::Relaxed);
    }

    pub fn bytes(&self) -> u64 {
        self.bytes.load(Ordering::Relaxed)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SenderStats {
    pub bytes_sent: u64,
    pub frames: u64,
    pub resumed_chunks: u64,
    pub resumed_bytes: u64,
    pub total_chunks: u64,
    pub elapsed: Duration,
    pub blake3: Option<blake3::Hash>,
}

/// TCP entry point: wrap each socket as a [`DataStream`] and run the sender.
pub fn send(options: SenderOptions, streams: Vec<TcpStream>) -> Result<SenderStats> {
    validate_options(&options, streams.len())?;
    let streams = streams
        .into_iter()
        .map(DataStream::from_tcp)
        .collect::<Result<Vec<_>>>()?;
    send_streams(options, streams)
}

/// Run the sender over pre-wrapped blocking streams.
pub fn send_streams(options: SenderOptions, streams: Vec<DataStream>) -> Result<SenderStats> {
    validate_options(&options, streams.len())?;

    let file = File::open(&options.source).map_err(|err| {
        QsyncError::Target(format!("open source {}: {err}", options.source.display()))
    })?;
    let metadata = file
        .metadata()
        .map_err(|err| QsyncError::Target(format!("stat source: {err}")))?;
    let size = metadata.len();
    let start_identity = SourceIdentity::from_metadata(&metadata)?;
    if start_identity != options.expected_source {
        return Err(QsyncError::SourceChanged);
    }
    let plan = ChunkPlan::new(size, options.chunk_size)?;
    if options.resume_bitmap.chunk_count() != plan.chunk_count() {
        return Err(QsyncError::Protocol(format!(
            "resume bitmap has {} chunks, expected {}",
            options.resume_bitmap.chunk_count(),
            plan.chunk_count()
        )));
    }

    let skipped_chunks = plan
        .iter()
        .filter(|chunk| options.resume_bitmap.is_set(chunk.id).unwrap_or(false))
        .count() as u64;
    let skipped_bytes: u64 = plan
        .iter()
        .filter(|chunk| options.resume_bitmap.is_set(chunk.id).unwrap_or(false))
        .map(|chunk| chunk.length as u64)
        .sum();
    let sent_bytes = size.saturating_sub(skipped_bytes);
    let total_chunks = plan.chunk_count();

    let summary = if options.blake3 {
        Some(Arc::new(Blake3Summary::new(
            options.chunk_size,
            plan.chunk_count(),
        )?))
    } else {
        None
    };
    let skipped: Vec<Chunk> = plan
        .iter()
        .filter(|chunk| options.resume_bitmap.is_set(chunk.id).unwrap_or(false))
        .collect();

    let file = Arc::new(file);
    let scheduler = Arc::new(ChunkScheduler::with_completed(plan, options.resume_bitmap)?);
    let started = Arc::new(OnceLock::new());
    let limiter = options
        .bw_limit
        .map(|rate| Arc::new(RateLimiter::new(rate, Instant::now())));

    let cancel_streams: Vec<_> = streams.iter().map(DataStream::shutdown_handle).collect();

    let skipped_handle = match &summary {
        Some(summary) if !skipped.is_empty() => {
            let file = Arc::clone(&file);
            let summary = Arc::clone(summary);
            Some(thread::spawn(move || {
                hash_skipped_chunks(&file, &skipped, &summary)
            }))
        }
        _ => None,
    };

    let mut handles = Vec::with_capacity(streams.len());
    for stream in streams {
        let file = Arc::clone(&file);
        let scheduler = Arc::clone(&scheduler);
        let started = Arc::clone(&started);
        let max_inflight = options.inflight;
        let expected_identity = start_identity;
        let transfer_id = options.transfer_id;
        let token = options.token;
        let progress = options.progress.clone();
        let summary = summary.clone();
        let limiter = limiter.clone();
        handles.push(thread::spawn(move || {
            sender_worker(
                stream,
                file,
                scheduler,
                started,
                max_inflight,
                expected_identity,
                transfer_id,
                token,
                progress,
                summary,
                limiter,
            )
        }));
    }

    let mut frames = 0u64;
    let mut first_error: Option<QsyncError> = None;
    let mut streams_shutdown = false;
    while !handles.is_empty() {
        let mut index = 0;
        while index < handles.len() {
            if handles[index].is_finished() {
                let handle = handles.swap_remove(index);
                match handle.join() {
                    Ok(Ok(count)) => frames += count,
                    Ok(Err(err)) => {
                        if first_error.is_none() {
                            first_error = Some(err);
                        }
                    }
                    Err(_) => {
                        if first_error.is_none() {
                            first_error =
                                Some(QsyncError::Internal("sender worker panicked".into()));
                        }
                    }
                }
            } else {
                index += 1;
            }
        }
        if first_error.is_some() && !streams_shutdown {
            shutdown_streams(&cancel_streams);
            if let Some(limiter) = &limiter {
                limiter.cancel();
            }
            streams_shutdown = true;
        }
        if !handles.is_empty() {
            thread::sleep(Duration::from_millis(10));
        }
    }
    if let Some(handle) = skipped_handle {
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if first_error.is_none() {
                    first_error = Some(err);
                }
            }
            Err(_) => {
                if first_error.is_none() {
                    first_error = Some(QsyncError::Internal(
                        "blake3 summary thread panicked".into(),
                    ));
                }
            }
        }
    }
    if let Some(err) = first_error {
        return Err(err);
    }

    let end_identity = SourceIdentity::from_metadata(
        &file
            .metadata()
            .map_err(|err| QsyncError::Target(format!("restat source: {err}")))?,
    )?;
    if end_identity != start_identity {
        return Err(QsyncError::SourceChanged);
    }

    let elapsed = started
        .get()
        .map(Instant::elapsed)
        .unwrap_or(Duration::ZERO);
    let blake3 = match &summary {
        Some(summary) => Some(summary.finalize()?),
        None => None,
    };
    Ok(SenderStats {
        bytes_sent: sent_bytes,
        frames,
        resumed_chunks: skipped_chunks,
        resumed_bytes: skipped_bytes,
        total_chunks,
        elapsed,
        blake3,
    })
}

#[allow(clippy::too_many_arguments)]
fn sender_worker(
    stream: DataStream,
    file: Arc<File>,
    scheduler: Arc<ChunkScheduler>,
    started: Arc<OnceLock<Instant>>,
    max_inflight: usize,
    expected_identity: SourceIdentity,
    transfer_id: [u8; TRANSFER_ID_BYTES],
    token: [u8; TOKEN_BYTES],
    progress: Option<Arc<Progress>>,
    summary: Option<Arc<Blake3Summary>>,
    limiter: Option<Arc<RateLimiter>>,
) -> Result<u64> {
    let (reader, mut writer, finish) = stream.into_parts();
    let mut reader = FrameReader::new(BufReader::with_capacity(DEFAULT_READ_BUFFER_SIZE, reader));

    let mut auth = [0u8; TRANSFER_ID_BYTES + TOKEN_BYTES];
    auth[..TRANSFER_ID_BYTES].copy_from_slice(&transfer_id);
    auth[TRANSFER_ID_BYTES..].copy_from_slice(&token);
    frame::write_frame(&mut *writer, FrameType::Auth, 0, 0, &auth).map_err(connection_io)?;

    let response = reader
        .next_frame()
        .map_err(connection_io)?
        .ok_or_else(|| QsyncError::DataConnection("connection closed before AUTH_OK".into()))?;
    if response.header.frame_type != FrameType::Error
        && (response.header.chunk_id != 0 || response.header.offset != 0)
    {
        return Err(QsyncError::Protocol(
            "non-data frame must use chunk_id=0 and offset=0".into(),
        ));
    }
    match response.header.frame_type {
        FrameType::AuthOk => {
            if !response.payload.is_empty() {
                return Err(QsyncError::Protocol("AUTH_OK payload must be empty".into()));
            }
        }
        FrameType::Error => {
            let (code, message) = frame::decode_error(response.payload)?;
            return Err(QsyncError::DataConnection(format!(
                "server error {code}: {message}"
            )));
        }
        other => {
            return Err(QsyncError::Protocol(format!(
                "expected AUTH_OK, got {other:?}"
            )));
        }
    }

    let mut buffer = FrameBuffer::new(FRAME_SIZE)?;
    let mut inflight: Vec<u64> = Vec::with_capacity(max_inflight);
    let mut frames = 0u64;

    while let Some(chunk) = scheduler.next_chunk() {
        frames += send_chunk(
            writer.as_mut(),
            &file,
            chunk,
            &mut buffer,
            limiter.as_deref(),
            &started,
            progress.as_deref(),
            summary.as_deref(),
        )?;
        let current = SourceIdentity::from_metadata(
            &file
                .metadata()
                .map_err(|err| QsyncError::Target(format!("restat source: {err}")))?,
        )?;
        if current != expected_identity {
            return Err(QsyncError::SourceChanged);
        }
        inflight.push(chunk.id);

        if inflight.len() >= max_inflight {
            read_acks(&mut reader, &mut inflight, 1)?;
        }
    }

    while !inflight.is_empty() {
        read_acks(&mut reader, &mut inflight, 1)?;
    }

    writer.flush().ok();
    finish();
    Ok(frames)
}

#[allow(clippy::too_many_arguments)]
fn send_chunk(
    writer: &mut dyn StreamWrite,
    file: &File,
    chunk: Chunk,
    buffer: &mut FrameBuffer,
    limiter: Option<&RateLimiter>,
    started: &OnceLock<Instant>,
    progress: Option<&Progress>,
    summary: Option<&Blake3Summary>,
) -> Result<u64> {
    let mut sent = 0u64;
    let mut frames = 0u64;
    let mut hasher = summary.map(|_| {
        let mut hasher = blake3::Hasher::new();
        hasher.set_input_offset(chunk.offset);
        hasher
    });

    while sent < chunk.length as u64 {
        let length = (chunk.length as u64 - sent).min(FRAME_SIZE as u64) as usize;
        {
            let payload = buffer.payload_mut(length)?;
            read_exact_at(file, payload, chunk.offset + sent).map_err(|err| {
                QsyncError::Target(format!(
                    "read source at offset {}: {err}",
                    chunk.offset + sent
                ))
            })?;
        }

        let checksum = checksum::frame_checksum(buffer.payload());
        if let Some(hasher) = hasher.as_mut() {
            hasher.update(buffer.payload());
        }
        let header = FrameHeader {
            frame_type: FrameType::ChunkData,
            chunk_id: chunk.id,
            offset: chunk.offset + sent,
            length: length as u32,
            checksum,
        };
        buffer.set_header(&header)?;

        started.get_or_init(Instant::now);
        if let Some(limiter) = limiter {
            limiter.acquire(length as u64)?;
        }
        writer
            .send_frame(buffer)
            .map_err(|err| QsyncError::DataConnection(format!("write chunk frame: {err}")))?;
        if let Some(progress) = progress {
            progress.add(length as u64);
        }

        sent += length as u64;
        frames += 1;
    }

    if let (Some(summary), Some(hasher)) = (summary, hasher.as_ref()) {
        summary.record(chunk, hasher);
    }
    Ok(frames)
}

/// Hash chunks that a resumed transfer skipped because they were already
/// committed. Runs alongside the workers so the summary covers the whole
/// file without another pass after the transfer.
fn hash_skipped_chunks(file: &File, chunks: &[Chunk], summary: &Blake3Summary) -> Result<()> {
    let mut buffer = vec![0u8; FRAME_SIZE];
    for chunk in chunks {
        let mut hasher = blake3::Hasher::new();
        hasher.set_input_offset(chunk.offset);
        let mut done = 0u64;
        while done < u64::from(chunk.length) {
            let length = (u64::from(chunk.length) - done).min(buffer.len() as u64) as usize;
            read_exact_at(file, &mut buffer[..length], chunk.offset + done).map_err(|err| {
                QsyncError::Target(format!(
                    "read source at offset {}: {err}",
                    chunk.offset + done
                ))
            })?;
            hasher.update(&buffer[..length]);
            done += length as u64;
        }
        summary.record(*chunk, &hasher);
    }
    Ok(())
}

fn read_acks<R: Read>(
    reader: &mut FrameReader<BufReader<R>>,
    inflight: &mut Vec<u64>,
    min_acks: usize,
) -> Result<()> {
    let mut acks = 0usize;
    while acks < min_acks {
        let frame = reader.next_frame().map_err(connection_io)?.ok_or_else(|| {
            QsyncError::DataConnection("connection closed before ACK_COMMIT".into())
        })?;
        match frame.header.frame_type {
            FrameType::AckCommit => {}
            FrameType::Error => {
                let (code, message) = frame::decode_error(frame.payload)?;
                return Err(QsyncError::DataConnection(format!(
                    "server error {code}: {message}"
                )));
            }
            other => {
                return Err(QsyncError::Protocol(format!(
                    "expected ACK_COMMIT, got {other:?}"
                )));
            }
        }
        if frame.header.chunk_id != 0 || frame.header.offset != 0 {
            return Err(QsyncError::Protocol(
                "ACK_COMMIT must use chunk_id=0 and offset=0".into(),
            ));
        }

        let ids = frame::decode_ack_commit(frame.payload)?;
        if ids.is_empty() {
            return Err(QsyncError::Protocol(
                "ACK_COMMIT contained no chunk ids".into(),
            ));
        }
        for id in ids {
            let position = inflight
                .iter()
                .position(|inflight_id| *inflight_id == id)
                .ok_or_else(|| {
                    QsyncError::Protocol(format!("ACK_COMMIT for unknown chunk {id}"))
                })?;
            inflight.remove(position);
            acks += 1;
        }
    }
    Ok(())
}

fn shutdown_streams(streams: &[CloseHook]) {
    for shutdown in streams {
        shutdown();
    }
}

fn connection_io(err: QsyncError) -> QsyncError {
    match err {
        QsyncError::Io(err) => QsyncError::DataConnection(format!("data connection: {err}")),
        other => other,
    }
}

fn validate_options(options: &SenderOptions, stream_count: usize) -> Result<()> {
    if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&options.chunk_size)
        || options.chunk_size % CHUNK_SIZE_ALIGNMENT != 0
    {
        return Err(QsyncError::Config(format!(
            "chunk size must be {MIN_CHUNK_SIZE}..={MAX_CHUNK_SIZE} and {CHUNK_SIZE_ALIGNMENT}-byte aligned"
        )));
    }
    if options.blake3 && !options.chunk_size.is_power_of_two() {
        return Err(QsyncError::Config(
            "--blake3 requires a power-of-two chunk size (4/8/16/32/64 MiB)".into(),
        ));
    }
    if options.bw_limit == Some(0) {
        return Err(QsyncError::Config(
            "bandwidth limit must be greater than zero".into(),
        ));
    }
    if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&options.parallel) {
        return Err(QsyncError::Config(format!(
            "parallel must be {MIN_PARALLEL}..={MAX_PARALLEL}"
        )));
    }
    if !(1..=MAX_INFLIGHT).contains(&options.inflight) {
        return Err(QsyncError::Config(format!(
            "inflight must be 1..={MAX_INFLIGHT}"
        )));
    }
    if stream_count != options.parallel {
        return Err(QsyncError::Config(format!(
            "got {stream_count} data streams, expected {}",
            options.parallel
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fill_pattern(bytes: &mut [u8]) {
        let mut state = 0x9e37_79b9_7f4a_7c15u64;
        for byte in bytes {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            *byte = (state >> 24) as u8;
        }
    }

    #[test]
    fn rejects_zero_bandwidth_limit() {
        let mut options = SenderOptions {
            source: PathBuf::from("unused"),
            expected_source: SourceIdentity {
                size: 0,
                mtime_ns: 0,
                ino: 0,
                dev: 0,
            },
            chunk_size: MIN_CHUNK_SIZE,
            parallel: 1,
            inflight: 1,
            resume_bitmap: Bitmap::new(1).unwrap(),
            transfer_id: [0; TRANSFER_ID_BYTES],
            token: [0; TOKEN_BYTES],
            progress: None,
            blake3: false,
            bw_limit: Some(0),
        };
        let err = validate_options(&options, 1).unwrap_err();
        assert!(matches!(err, QsyncError::Config(_)), "{err}");
        options.bw_limit = Some(1024);
        validate_options(&options, 1).unwrap();
    }

    #[test]
    fn hashes_skipped_chunks_for_resume() {
        let dir = std::env::temp_dir().join(format!(
            "qsync-sender-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("source.bin");
        let size = 5 * 1024 * 1024u64 + 1234;
        let mut data = vec![0u8; size as usize];
        fill_pattern(&mut data);
        std::fs::write(&path, &data).unwrap();

        let file = File::open(&path).unwrap();
        let chunk_size = 4 * 1024 * 1024;
        let plan = ChunkPlan::new(size, chunk_size).unwrap();
        let chunks: Vec<Chunk> = plan.iter().collect();
        let summary = Blake3Summary::new(chunk_size, plan.chunk_count()).unwrap();
        hash_skipped_chunks(&file, &chunks, &summary).unwrap();

        assert_eq!(summary.finalize().unwrap(), blake3::hash(&data));
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
