//! M3: resumable framed transfer prototype built on qsync-core.
//!
//! Adds to M2:
//!   - `<dest>.qsync.part` / `<dest>.qsync.meta`
//!   - 88-byte meta header, completion bitmap, per-chunk hashes, BLAKE3 trailer
//!   - checkpoint coordinator: fdatasync data, atomic meta update, then ACK
//!   - final fdatasync + rename + directory fsync + meta removal
//!   - sender-side resume bitmap skip
//!
//! The control plane is still a prototype: the receiver prints the resume
//! bitmap on its READY line instead of using the SSH JSON protocol.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use qsync_core::buffer::FrameBuffer;
use qsync_core::checkpoint::{Bitmap, SourceIdentity, TransferMeta};
use qsync_core::checksum::{self, ChunkHasher};
use qsync_core::chunk::{Chunk, ChunkPlan};
use qsync_core::config::MAX_INFLIGHT_CHUNKS_PER_WORKER;
use qsync_core::fileio::{preallocate, read_exact_at, write_all_at};
use qsync_core::protocol::frame::{self, FrameHeader, FrameReader, FrameType, MAX_FRAME_PAYLOAD};
use qsync_core::scheduler::ChunkScheduler;
use serde_json::{Value, json};

const FRAME_SIZE: usize = MAX_FRAME_PAYLOAD;
const DEFAULT_CHECKPOINT_INTERVAL_MS: u64 = 2_000;
const DEFAULT_CRASH_CHECKPOINT_DIVISOR: u64 = 32;

#[derive(Debug, Parser)]
#[command(name = "m3-resume", about = "qsync M3 checkpoint/resume prototype")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Receiver: resume from .meta/.part, checkpoint, and finalize.
    Receiver(ReceiverArgs),
    /// Sender: read a file and skip chunks already in the resume bitmap.
    Sender(SenderArgs),
    /// Local experiment: spawn receiver and sender as child processes.
    Local(LocalArgs),
}

#[derive(Debug, clap::Args)]
struct ReceiverArgs {
    /// Final output file.
    #[arg(long)]
    out: PathBuf,
    /// Expected file size in bytes.
    #[arg(long)]
    size: u64,
    /// Address to bind, e.g. 127.0.0.1:0.
    #[arg(long, default_value = "127.0.0.1:0")]
    bind: String,
    /// Number of data connections to accept.
    #[arg(long, default_value_t = 8)]
    connections: usize,
    /// Chunk size, e.g. 16MiB.
    #[arg(long, default_value = "16MiB", value_parser = parse_size)]
    chunk_size: u64,
    /// Allow replacing an existing destination / discarding incompatible state.
    #[arg(long)]
    overwrite: bool,
    /// Skip the post-transfer output file hash (prototype tuning).
    #[arg(long)]
    skip_file_hash: bool,
    /// Source size recorded in meta (defaults to --size).
    #[arg(long)]
    source_size: Option<u64>,
    /// Source mtime in nanoseconds recorded in meta.
    #[arg(long)]
    source_mtime_ns: Option<i64>,
    /// Source inode recorded in meta.
    #[arg(long)]
    source_ino: Option<u64>,
    /// Source device recorded in meta.
    #[arg(long)]
    source_dev: Option<u64>,
    /// Commit after this many received bytes (prototype tuning).
    #[arg(long, default_value = "256MiB", value_parser = parse_size)]
    checkpoint_bytes: u64,
    /// Commit after this many milliseconds (prototype tuning).
    #[arg(long, default_value_t = DEFAULT_CHECKPOINT_INTERVAL_MS)]
    checkpoint_interval_ms: u64,
}

#[derive(Debug, clap::Args)]
struct SenderArgs {
    /// Receiver address, e.g. 127.0.0.1:40000.
    #[arg(long)]
    connect: String,
    /// Source file.
    #[arg(long)]
    file: PathBuf,
    /// Number of data connections.
    #[arg(long, default_value_t = 8)]
    connections: usize,
    /// Chunk size, e.g. 16MiB.
    #[arg(long, default_value = "16MiB", value_parser = parse_size)]
    chunk_size: u64,
    /// Max in-flight chunks per connection (prototype tuning; default 2).
    #[arg(long, default_value_t = MAX_INFLIGHT_CHUNKS_PER_WORKER)]
    inflight: usize,
    /// Resume bitmap as lowercase hex ("-" means empty).
    #[arg(long)]
    resume_bitmap: Option<String>,
}

#[derive(Debug, clap::Args)]
struct LocalArgs {
    /// Source file.
    #[arg(long)]
    file: PathBuf,
    /// Number of data connections.
    #[arg(long, default_value_t = 8)]
    connections: usize,
    /// Chunk size, e.g. 16MiB.
    #[arg(long, default_value = "16MiB", value_parser = parse_size)]
    chunk_size: u64,
    /// Max in-flight chunks per connection (prototype tuning; default 2).
    #[arg(long, default_value_t = MAX_INFLIGHT_CHUNKS_PER_WORKER)]
    inflight: usize,
    /// Skip post-transfer full-file and chunk-hash verification.
    #[arg(long)]
    no_verify: bool,
    /// Keep the received file at this path (default: temporary file, removed).
    #[arg(long)]
    out: Option<PathBuf>,
    /// Keep the temporary received file.
    #[arg(long)]
    keep: bool,
    /// Allow replacing an existing explicit output.
    #[arg(long)]
    overwrite: bool,
    /// Commit after this many received bytes.
    #[arg(long, default_value = "256MiB", value_parser = parse_size)]
    checkpoint_bytes: u64,
    /// Commit after this many milliseconds.
    #[arg(long, default_value_t = DEFAULT_CHECKPOINT_INTERVAL_MS)]
    checkpoint_interval_ms: u64,
    /// Fault injection: kill receiver and sender at this percentage, then resume.
    #[arg(long, value_parser = clap::value_parser!(u8).range(1..=99))]
    crash_at_percent: Option<u8>,
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Receiver(args) => run_receiver(args),
        Cmd::Sender(args) => run_sender(args),
        Cmd::Local(args) => run_local(args),
    };

    if let Err(err) = result {
        eprintln!("m3-resume: {err:#}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// Receiver state
// ---------------------------------------------------------------------------

const CHUNK_UNSEEN: u8 = 0;
const CHUNK_IN_PROGRESS: u8 = 1;
const CHUNK_DONE: u8 = 2;

struct ChunkTable {
    states: Vec<u8>,
    hashes: Vec<[u8; 32]>,
}

struct PendingChunk {
    id: u64,
    hash: [u8; 32],
}

struct CommitState {
    meta: TransferMeta,
    pending: Vec<PendingChunk>,
    pending_bytes: u64,
    last_commit: Instant,
    abort: Option<String>,
}

struct ReceiverState {
    plan: ChunkPlan,
    connections: usize,
    chunks: Mutex<ChunkTable>,
    commit: Mutex<CommitState>,
    commit_cv: Condvar,
    done_chunks: AtomicU64,
    finished_workers: AtomicU64,
    waiting_workers: AtomicU64,
    bytes: AtomicU64,
    frames: AtomicU64,
    duplicate_bytes: AtomicU64,
    checkpoints: AtomicU64,
}

impl ReceiverState {
    fn new(plan: ChunkPlan, meta: TransferMeta, connections: usize) -> Self {
        let count = plan.chunk_count() as usize;
        let mut states = vec![CHUNK_UNSEEN; count];
        let mut done_chunks = 0u64;
        for id in 0..plan.chunk_count() {
            if meta.is_chunk_committed(id).unwrap_or(false) {
                states[id as usize] = CHUNK_DONE;
                done_chunks += 1;
            }
        }
        let hashes = meta.chunk_hashes.clone();
        Self {
            plan,
            connections,
            chunks: Mutex::new(ChunkTable { states, hashes }),
            commit: Mutex::new(CommitState {
                meta,
                pending: Vec::new(),
                pending_bytes: 0,
                last_commit: Instant::now(),
                abort: None,
            }),
            commit_cv: Condvar::new(),
            done_chunks: AtomicU64::new(done_chunks),
            finished_workers: AtomicU64::new(0),
            waiting_workers: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            duplicate_bytes: AtomicU64::new(0),
            checkpoints: AtomicU64::new(0),
        }
    }

    fn begin_chunk(&self, chunk: Chunk) -> Result<()> {
        let mut table = self
            .chunks
            .lock()
            .map_err(|_| anyhow!("chunk table poisoned"))?;
        let state = &mut table.states[chunk.id as usize];
        match *state {
            CHUNK_UNSEEN => {
                *state = CHUNK_IN_PROGRESS;
                Ok(())
            }
            CHUNK_IN_PROGRESS => bail!(
                "chunk {} is already in progress on another connection",
                chunk.id
            ),
            CHUNK_DONE => bail!("duplicate chunk {} before its commit", chunk.id),
            _ => unreachable!("invalid chunk state"),
        }
    }

    fn finish_chunk(&self, chunk: Chunk, hash: [u8; 32]) -> Result<()> {
        {
            let mut table = self
                .chunks
                .lock()
                .map_err(|_| anyhow!("chunk table poisoned"))?;
            if table.states[chunk.id as usize] != CHUNK_IN_PROGRESS {
                bail!("chunk {} was not marked in progress", chunk.id);
            }
            table.states[chunk.id as usize] = CHUNK_DONE;
            table.hashes[chunk.id as usize] = hash;
        }

        {
            let mut commit = self
                .commit
                .lock()
                .map_err(|_| anyhow!("commit state poisoned"))?;
            commit.pending.push(PendingChunk { id: chunk.id, hash });
            commit.pending_bytes = commit.pending_bytes.saturating_add(chunk.length as u64);
        }
        self.done_chunks.fetch_add(1, Ordering::SeqCst);
        self.commit_cv.notify_all();
        Ok(())
    }

    fn wait_for_commit(&self, chunk_id: u64) -> Result<()> {
        self.waiting_workers.fetch_add(1, Ordering::SeqCst);
        self.commit_cv.notify_all();
        let result = (|| {
            let mut commit = self
                .commit
                .lock()
                .map_err(|_| anyhow!("commit state poisoned"))?;
            loop {
                if let Some(reason) = &commit.abort {
                    bail!("receiver aborted: {reason}");
                }
                if commit.meta.is_chunk_committed(chunk_id)? {
                    return Ok(());
                }
                commit = self
                    .commit_cv
                    .wait(commit)
                    .map_err(|_| anyhow!("commit state poisoned"))?;
            }
        })();
        self.waiting_workers.fetch_sub(1, Ordering::SeqCst);
        result
    }

    fn is_committed(&self, chunk_id: u64) -> Result<bool> {
        let commit = self
            .commit
            .lock()
            .map_err(|_| anyhow!("commit state poisoned"))?;
        Ok(commit.meta.is_chunk_committed(chunk_id)?)
    }

    fn abort(&self, reason: String) {
        if let Ok(mut commit) = self.commit.lock() {
            if commit.abort.is_none() {
                commit.abort = Some(reason);
            }
        }
        self.commit_cv.notify_all();
    }

    fn abort_reason(&self) -> Option<String> {
        self.commit
            .lock()
            .ok()
            .and_then(|commit| commit.abort.clone())
    }

    fn meta_snapshot(&self) -> Result<TransferMeta> {
        Ok(self
            .commit
            .lock()
            .map_err(|_| anyhow!("commit state poisoned"))?
            .meta
            .clone())
    }

    fn verify_complete(&self) -> Result<()> {
        let commit = self
            .commit
            .lock()
            .map_err(|_| anyhow!("commit state poisoned"))?;
        if !commit.meta.is_complete() {
            bail!(
                "bitmap is not complete: {}/{} chunks committed",
                commit.meta.completed_chunks(),
                self.plan.chunk_count()
            );
        }
        Ok(())
    }

    /// Commit pending chunks when the byte threshold, time interval, or final
    /// condition says so. Data is fdatasync'd before the meta update and ACK.
    fn maybe_commit(
        &self,
        file: &File,
        meta_path: &Path,
        checkpoint_bytes: u64,
        checkpoint_interval: Duration,
        force: bool,
    ) -> Result<bool> {
        let pending = {
            let mut commit = self
                .commit
                .lock()
                .map_err(|_| anyhow!("commit state poisoned"))?;
            if commit.pending.is_empty() {
                return Ok(false);
            }
            let all_done = self.done_chunks.load(Ordering::SeqCst) == self.plan.chunk_count();
            // If every worker is blocked on a commit, waiting for the 2 s timer
            // would stall a fully loaded transfer, so commit the pending batch.
            let idle_workers = self.finished_workers.load(Ordering::SeqCst)
                + self.waiting_workers.load(Ordering::SeqCst)
                >= self.connections as u64;
            let due = force
                || all_done
                || idle_workers
                || commit.pending_bytes >= checkpoint_bytes
                || commit.last_commit.elapsed() >= checkpoint_interval;
            if !due {
                return Ok(false);
            }
            commit.pending_bytes = 0;
            std::mem::take(&mut commit.pending)
        };

        file.sync_data().context("fdatasync .part")?;

        let mut new_meta = self
            .commit
            .lock()
            .map_err(|_| anyhow!("commit state poisoned"))?
            .meta
            .clone();
        for chunk in &pending {
            new_meta.set_chunk_committed(chunk.id, chunk.hash)?;
        }
        let encoded = new_meta.encode()?;
        write_meta_atomic(meta_path, &encoded)?;

        {
            let mut commit = self
                .commit
                .lock()
                .map_err(|_| anyhow!("commit state poisoned"))?;
            commit.meta = new_meta;
            commit.last_commit = Instant::now();
        }
        self.checkpoints.fetch_add(1, Ordering::Relaxed);
        self.commit_cv.notify_all();
        Ok(true)
    }
}

struct WorkerDone {
    state: Arc<ReceiverState>,
}

impl Drop for WorkerDone {
    fn drop(&mut self) {
        self.state.finished_workers.fetch_add(1, Ordering::SeqCst);
        self.state.commit_cv.notify_all();
    }
}

// ---------------------------------------------------------------------------
// Receiver
// ---------------------------------------------------------------------------

fn run_receiver(args: ReceiverArgs) -> Result<()> {
    validate_connections(args.connections)?;
    validate_checkpoint(args.checkpoint_bytes, args.checkpoint_interval_ms)?;

    let plan = plan_for(args.size, args.chunk_size)?;
    if plan.file_size() != args.size {
        bail!("internal size mismatch");
    }

    let prepared = prepare_receiver(&args, plan)?;
    let meta = prepared.meta.clone();
    let initial_completed = meta.completed_chunks();
    let state = Arc::new(ReceiverState::new(plan, meta.clone(), args.connections));

    let listener =
        TcpListener::bind(args.bind.as_str()).with_context(|| format!("bind {}", args.bind))?;
    let local_addr = listener.local_addr().context("get local address")?;
    let bitmap_hex = if meta.bitmap.as_bytes().is_empty() {
        "-".to_string()
    } else {
        hex::encode(meta.bitmap.as_bytes())
    };
    println!(
        "READY {} {} {} {}",
        local_addr.port(),
        bitmap_hex,
        initial_completed,
        plan.chunk_count()
    );
    io::stdout().flush().context("flush READY")?;

    let started = Arc::new(OnceLock::new());
    let mut handles = Vec::with_capacity(args.connections);
    for _ in 0..args.connections {
        let (stream, _peer) = listener.accept().context("accept data connection")?;
        let file = Arc::clone(&prepared.file);
        let state = Arc::clone(&state);
        let started = Arc::clone(&started);
        handles.push(thread::spawn(move || {
            let _done = WorkerDone {
                state: Arc::clone(&state),
            };
            match panic::catch_unwind(AssertUnwindSafe(|| {
                handle_receiver_conn(stream, file, Arc::clone(&state), started)
            })) {
                Ok(Ok(())) => Ok(()),
                Ok(Err(err)) => {
                    state.abort(format!("{err:#}"));
                    Err(err)
                }
                Err(_) => {
                    let message = "receiver worker panicked".to_string();
                    state.abort(message.clone());
                    Err(anyhow!(message))
                }
            }
        }));
    }

    let mut main_error: Option<anyhow::Error> = None;
    let checkpoint_interval = Duration::from_millis(args.checkpoint_interval_ms);
    loop {
        if main_error.is_none() {
            match state.maybe_commit(
                &prepared.file,
                &prepared.meta_path,
                args.checkpoint_bytes,
                checkpoint_interval,
                false,
            ) {
                Ok(_) => {}
                Err(err) => {
                    state.abort(format!("{err:#}"));
                    main_error = Some(err);
                }
            }
        }

        if state.finished_workers.load(Ordering::SeqCst) >= args.connections as u64 {
            break;
        }

        let commit = state
            .commit
            .lock()
            .map_err(|_| anyhow!("commit state poisoned"))?;
        if state.finished_workers.load(Ordering::SeqCst) < args.connections as u64 {
            let _ = state
                .commit_cv
                .wait_timeout(commit, Duration::from_millis(20))
                .map_err(|_| anyhow!("commit state poisoned"))?;
        }
    }

    for handle in handles {
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if main_error.is_none() {
                    main_error = Some(err);
                }
            }
            Err(_) => {
                if main_error.is_none() {
                    main_error = Some(anyhow!("receiver worker panicked"));
                }
            }
        }
    }

    if main_error.is_none() {
        if let Some(reason) = state.abort_reason() {
            main_error = Some(anyhow!("{reason}"));
        }
    }
    if main_error.is_none() {
        if let Err(err) = state.maybe_commit(
            &prepared.file,
            &prepared.meta_path,
            args.checkpoint_bytes,
            checkpoint_interval,
            true,
        ) {
            state.abort(format!("{err:#}"));
            main_error = Some(err);
        }
    }
    if main_error.is_none() {
        if let Some(reason) = state.abort_reason() {
            main_error = Some(anyhow!("{reason}"));
        }
    }
    if let Some(err) = main_error {
        return Err(err);
    }

    state.verify_complete()?;
    let sync_started = Instant::now();
    if prepared.already_committed {
        std::fs::remove_file(&prepared.meta_path)
            .with_context(|| format!("remove meta {}", prepared.meta_path.display()))?;
        fsync_parent(&prepared.meta_path)?;
    } else {
        prepared
            .file
            .sync_all()
            .context("final fdatasync/fync of .part")?;
        if prepared.dest_path.exists() && !args.overwrite {
            bail!(
                "destination {} exists; pass --overwrite",
                prepared.dest_path.display()
            );
        }
        std::fs::rename(&prepared.part_path, &prepared.dest_path).with_context(|| {
            format!(
                "rename {} -> {}",
                prepared.part_path.display(),
                prepared.dest_path.display()
            )
        })?;
        fsync_parent(&prepared.dest_path)?;

        std::fs::remove_file(&prepared.meta_path)
            .with_context(|| format!("remove meta {}", prepared.meta_path.display()))?;
        fsync_parent(&prepared.meta_path)?;
    }
    let sync_elapsed = sync_started.elapsed();

    let bytes = state.bytes.load(Ordering::Relaxed);
    let frames = state.frames.load(Ordering::Relaxed);
    let duplicate_bytes = state.duplicate_bytes.load(Ordering::Relaxed);
    let checkpoints = state.checkpoints.load(Ordering::Relaxed);
    let data_elapsed = started
        .get()
        .map(|time| time.elapsed())
        .unwrap_or(Duration::ZERO);
    let final_meta = state.meta_snapshot()?;
    let file_hash = if args.skip_file_hash {
        None
    } else {
        Some(checksum::hash_file(&prepared.dest_path).context("hash output")?)
    };
    let chunk_hashes: Vec<String> = final_meta.chunk_hashes.iter().map(hex::encode).collect();

    println!(
        "{}",
        json!({
            "role": "receiver",
            "out": prepared.dest_path.display().to_string(),
            "part": prepared.part_path.display().to_string(),
            "meta": prepared.meta_path.display().to_string(),
            "bytes": bytes,
            "frames": frames,
            "chunks": plan.chunk_count(),
            "initial_completed_chunks": initial_completed,
            "completed_chunks": final_meta.completed_chunks(),
            "checkpoints": checkpoints,
            "duplicate_bytes": duplicate_bytes,
            "connections": args.connections,
            "chunk_size": args.chunk_size,
            "already_committed": prepared.already_committed,
            "elapsed_ms": duration_ms(data_elapsed),
            "sync_ms": duration_ms(sync_elapsed),
            "throughput_mib_s": throughput_mib_s(bytes, data_elapsed),
            "file_hash": file_hash.map(hex::encode),
            "chunk_hashes": chunk_hashes,
        })
    );
    Ok(())
}

struct OpenChunk {
    chunk: Chunk,
    next_offset: u64,
    hasher: ChunkHasher,
}

struct DiscardChunk {
    chunk: Chunk,
    next_offset: u64,
}

#[allow(clippy::large_enum_variant)]
enum ActiveChunk {
    Write(OpenChunk),
    Discard(DiscardChunk),
}

impl ActiveChunk {
    fn chunk(&self) -> Chunk {
        match self {
            Self::Write(open) => open.chunk,
            Self::Discard(open) => open.chunk,
        }
    }

    fn next_offset(&self) -> u64 {
        match self {
            Self::Write(open) => open.next_offset,
            Self::Discard(open) => open.next_offset,
        }
    }
}

fn handle_receiver_conn(
    stream: TcpStream,
    file: Arc<File>,
    state: Arc<ReceiverState>,
    started: Arc<OnceLock<Instant>>,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    let mut writer = stream.try_clone().context("clone data stream")?;
    writer.set_nodelay(true).ok();
    let mut reader = FrameReader::new(BufReader::with_capacity(64 * 1024, stream));
    let mut current: Option<ActiveChunk> = None;

    while let Some(frame) = reader.next_frame()? {
        if frame.header.frame_type != FrameType::ChunkData {
            bail!(
                "unexpected frame type {:?} on receive path",
                frame.header.frame_type
            );
        }

        let chunk = state
            .plan
            .chunk(frame.header.chunk_id)
            .ok_or_else(|| anyhow!("chunk id {} out of range", frame.header.chunk_id))?;

        match current.as_ref() {
            Some(active) if active.chunk().id != chunk.id => bail!(
                "chunk {} ended early at offset {}; chunk {} arrived",
                active.chunk().id,
                active.next_offset(),
                chunk.id
            ),
            Some(_) => {}
            None => {
                if frame.header.offset != chunk.offset {
                    bail!(
                        "chunk {} starts at offset {}, expected {}",
                        chunk.id,
                        frame.header.offset,
                        chunk.offset
                    );
                }
                if state.is_committed(chunk.id)? {
                    current = Some(ActiveChunk::Discard(DiscardChunk {
                        chunk,
                        next_offset: chunk.offset,
                    }));
                } else {
                    state.begin_chunk(chunk)?;
                    current = Some(ActiveChunk::Write(OpenChunk {
                        chunk,
                        next_offset: chunk.offset,
                        hasher: ChunkHasher::new(),
                    }));
                }
            }
        }

        let active = current.as_mut().expect("current chunk");
        if frame.header.offset != active.next_offset() {
            bail!(
                "chunk {} frame offset {} != expected {}",
                chunk.id,
                frame.header.offset,
                active.next_offset()
            );
        }
        let chunk_end = chunk.offset + chunk.length as u64;
        let expected_len = (chunk_end - active.next_offset()).min(FRAME_SIZE as u64) as usize;
        if frame.payload.len() != expected_len {
            bail!(
                "chunk {} frame length {} != expected {}",
                chunk.id,
                frame.payload.len(),
                expected_len
            );
        }

        match current.as_mut().expect("current chunk") {
            ActiveChunk::Write(open) => {
                write_all_at(&file, frame.payload, open.next_offset)
                    .context("write chunk frame")?;
                open.hasher.update_frame(&frame.header.checksum);
                open.next_offset += frame.payload.len() as u64;
                state
                    .bytes
                    .fetch_add(frame.payload.len() as u64, Ordering::Relaxed);
                started.get_or_init(Instant::now);
            }
            ActiveChunk::Discard(open) => {
                state
                    .duplicate_bytes
                    .fetch_add(frame.payload.len() as u64, Ordering::Relaxed);
                open.next_offset += frame.payload.len() as u64;
            }
        }
        state.frames.fetch_add(1, Ordering::Relaxed);

        let completed = match current.as_ref().expect("current chunk") {
            ActiveChunk::Write(open) => open.next_offset == chunk_end,
            ActiveChunk::Discard(open) => open.next_offset == chunk_end,
        };
        if completed {
            let active = current.take().expect("completed chunk");
            match active {
                ActiveChunk::Write(open) => {
                    let hash = open.hasher.finalize();
                    state.finish_chunk(open.chunk, hash)?;
                    state.wait_for_commit(open.chunk.id)?;
                    let ack = frame::encode_ack_commit(&[open.chunk.id])?;
                    frame::write_frame(&mut writer, FrameType::AckCommit, 0, 0, &ack)
                        .context("write ACK_COMMIT")?;
                }
                ActiveChunk::Discard(open) => {
                    let ack = frame::encode_ack_commit(&[open.chunk.id])?;
                    frame::write_frame(&mut writer, FrameType::AckCommit, 0, 0, &ack)
                        .context("write duplicate ACK_COMMIT")?;
                }
            }
        }
    }

    if let Some(active) = current {
        bail!(
            "chunk {} incomplete at offset {}, expected end {}",
            active.chunk().id,
            active.next_offset(),
            active.chunk().offset + active.chunk().length as u64
        );
    }
    writer.flush().ok();
    Ok(())
}

// ---------------------------------------------------------------------------
// Receiver file/meta preparation
// ---------------------------------------------------------------------------

struct PreparedReceiver {
    file: Arc<File>,
    dest_path: PathBuf,
    part_path: PathBuf,
    meta_path: PathBuf,
    meta: TransferMeta,
    already_committed: bool,
}

#[derive(Debug, Clone, Copy)]
struct ReceiverPaths<'a> {
    dest: &'a Path,
    part: &'a Path,
    meta: &'a Path,
    meta_tmp: &'a Path,
}

fn prepare_receiver(args: &ReceiverArgs, plan: ChunkPlan) -> Result<PreparedReceiver> {
    let dest = args.out.clone();
    let part = append_suffix(&dest, ".qsync.part");
    let meta_path = append_suffix(&dest, ".qsync.meta");
    let meta_tmp = append_suffix(&dest, ".qsync.meta.tmp");
    let paths = ReceiverPaths {
        dest: &dest,
        part: &part,
        meta: &meta_path,
        meta_tmp: &meta_tmp,
    };

    ensure_parent_dir(&dest)?;
    reject_symlink(&dest)?;
    reject_symlink(&part)?;
    reject_symlink(&meta_path)?;
    reject_symlink(&meta_tmp)?;
    if dest.is_dir() {
        bail!("destination {} is a directory", dest.display());
    }

    let source = source_identity(args);
    let mut existing = None;
    if meta_path.exists() {
        match load_meta(&meta_path) {
            Ok(meta) => {
                let problem = meta_problem(&meta, args, plan, &source);
                if let Some(problem) = problem {
                    if args.overwrite {
                        clean_residuals(paths)?;
                    } else {
                        bail!("{problem}");
                    }
                } else {
                    existing = Some(meta);
                }
            }
            Err(err) => {
                if args.overwrite {
                    clean_residuals(paths)?;
                } else {
                    return Err(err.context(format!("load meta {}", meta_path.display())));
                }
            }
        }
    }

    if let Some(meta) = existing {
        let part_exists = part.exists();
        if part_exists {
            let part_len = std::fs::metadata(&part)
                .with_context(|| format!("stat part {}", part.display()))?
                .len();
            if part_len != args.size {
                if args.overwrite {
                    clean_residuals(paths)?;
                } else {
                    bail!(
                        "part file size is {part_len}, expected {}; pass --overwrite to reset",
                        args.size
                    );
                }
            } else {
                if dest.exists() && !args.overwrite {
                    bail!(
                        "destination {} exists; pass --overwrite to replace it",
                        dest.display()
                    );
                }
                let file = OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&part)
                    .with_context(|| format!("open part {}", part.display()))?;
                return Ok(PreparedReceiver {
                    file: Arc::new(file),
                    dest_path: dest,
                    part_path: part,
                    meta_path,
                    meta,
                    already_committed: false,
                });
            }
        } else if meta.is_complete()
            && dest.exists()
            && std::fs::metadata(&dest)
                .with_context(|| format!("stat destination {}", dest.display()))?
                .len()
                == args.size
        {
            let file = File::open(&dest)
                .with_context(|| format!("open completed destination {}", dest.display()))?;
            return Ok(PreparedReceiver {
                file: Arc::new(file),
                dest_path: dest,
                part_path: part,
                meta_path,
                meta,
                already_committed: true,
            });
        } else if args.overwrite {
            clean_residuals(paths)?;
        } else {
            bail!(
                "meta exists but .part is missing and the destination is not a complete copy; pass --overwrite to reset"
            );
        }
    }

    // Fresh transfer.
    if part.exists() {
        if args.overwrite {
            clean_residuals(paths)?;
        } else {
            bail!(
                "part file {} exists without meta; pass --overwrite to reset",
                part.display()
            );
        }
    }
    if dest.exists() && !args.overwrite {
        bail!(
            "destination {} exists; pass --overwrite to replace it",
            dest.display()
        );
    }

    let transfer_id = random_transfer_id()?;
    let meta = TransferMeta::new(transfer_id, plan, source)?;
    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(&part)
        .with_context(|| format!("create part {}", part.display()))?;
    preallocate(&file, args.size)?;
    file.sync_all().context("fsync new .part")?;
    fsync_parent(&part)?;
    let encoded = meta.encode()?;
    write_meta_atomic(&meta_path, &encoded)?;
    Ok(PreparedReceiver {
        file: Arc::new(file),
        dest_path: dest,
        part_path: part,
        meta_path,
        meta,
        already_committed: false,
    })
}

fn source_identity(args: &ReceiverArgs) -> SourceIdentity {
    SourceIdentity {
        size: args.source_size.unwrap_or(args.size),
        mtime_ns: args.source_mtime_ns.unwrap_or(0),
        ino: args.source_ino.unwrap_or(0),
        dev: args.source_dev.unwrap_or(0),
    }
}

fn meta_problem(
    meta: &TransferMeta,
    args: &ReceiverArgs,
    plan: ChunkPlan,
    source: &SourceIdentity,
) -> Option<String> {
    if meta.file_size != args.size {
        return Some(format!(
            "meta file_size is {}, expected {}",
            meta.file_size, args.size
        ));
    }
    if meta.chunk_size != plan.chunk_size() {
        return Some(format!(
            "meta chunk_size is {}, expected {}",
            meta.chunk_size,
            plan.chunk_size()
        ));
    }
    if meta.chunk_count != plan.chunk_count() {
        return Some(format!(
            "meta chunk_count is {}, expected {}",
            meta.chunk_count,
            plan.chunk_count()
        ));
    }
    if &meta.source != source {
        return Some(format!(
            "source identity mismatch: meta {:?}, current {:?}",
            meta.source, source
        ));
    }
    None
}

fn load_meta(path: &Path) -> Result<TransferMeta> {
    let bytes = std::fs::read(path).with_context(|| format!("read meta {}", path.display()))?;
    Ok(TransferMeta::decode(&bytes)?)
}

// ---------------------------------------------------------------------------
// Sender
// ---------------------------------------------------------------------------

fn run_sender(args: SenderArgs) -> Result<()> {
    validate_connections(args.connections)?;
    validate_inflight(args.inflight)?;

    let file =
        File::open(&args.file).with_context(|| format!("open source {}", args.file.display()))?;
    let metadata = file.metadata().context("stat source")?;
    let size = metadata.len();
    let start_identity = SourceIdentity::from_metadata(&metadata)?;
    let plan = plan_for(size, args.chunk_size)?;

    let completed = match args.resume_bitmap.as_deref() {
        None | Some("-") | Some("") => Bitmap::new(plan.chunk_count())?,
        Some(encoded) => {
            let bytes = hex::decode(encoded).context("decode resume bitmap hex")?;
            Bitmap::from_bytes(plan.chunk_count(), bytes)?
        }
    };
    let skipped_chunks = plan
        .iter()
        .filter(|chunk| completed.is_set(chunk.id).unwrap_or(false))
        .count() as u64;
    let skipped_bytes: u64 = plan
        .iter()
        .filter(|chunk| completed.is_set(chunk.id).unwrap_or(false))
        .map(|chunk| chunk.length as u64)
        .sum();
    let sent_bytes = size.saturating_sub(skipped_bytes);

    let file = Arc::new(file);
    let scheduler = Arc::new(ChunkScheduler::with_completed(plan, completed)?);
    let started = Arc::new(OnceLock::new());

    let mut handles = Vec::with_capacity(args.connections);
    for _ in 0..args.connections {
        let stream = TcpStream::connect(args.connect.as_str())
            .with_context(|| format!("connect {}", args.connect))?;
        stream.set_nodelay(true).ok();

        let file = Arc::clone(&file);
        let scheduler = Arc::clone(&scheduler);
        let started = Arc::clone(&started);
        let max_inflight = args.inflight;
        let expected_identity = start_identity;

        handles.push(thread::spawn(move || {
            sender_worker(
                stream,
                file,
                scheduler,
                started,
                max_inflight,
                expected_identity,
            )
        }));
    }

    let mut frames = 0u64;
    let mut first_err: Option<anyhow::Error> = None;
    for handle in handles {
        match handle.join() {
            Ok(Ok(count)) => frames += count,
            Ok(Err(err)) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
            Err(_) => {
                if first_err.is_none() {
                    first_err = Some(anyhow!("sender worker panicked"));
                }
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }

    let end_identity = SourceIdentity::from_metadata(&file.metadata().context("restat source")?)?;
    if end_identity != start_identity {
        bail!("source file changed during transfer");
    }

    let elapsed = started
        .get()
        .map(|time| time.elapsed())
        .unwrap_or(Duration::ZERO);
    println!(
        "{}",
        json!({
            "role": "sender",
            "file": args.file.display().to_string(),
            "file_size": size,
            "bytes": sent_bytes,
            "frames": frames,
            "chunks": plan.chunk_count(),
            "resumed_chunks": skipped_chunks,
            "resumed_bytes": skipped_bytes,
            "connections": args.connections,
            "chunk_size": args.chunk_size,
            "inflight": args.inflight,
            "elapsed_ms": duration_ms(elapsed),
            "throughput_mib_s": throughput_mib_s(sent_bytes, elapsed),
        })
    );
    Ok(())
}

fn sender_worker(
    stream: TcpStream,
    file: Arc<File>,
    scheduler: Arc<ChunkScheduler>,
    started: Arc<OnceLock<Instant>>,
    max_inflight: usize,
    expected_identity: SourceIdentity,
) -> Result<u64> {
    let mut writer = stream.try_clone().context("clone data stream")?;
    let mut reader = FrameReader::new(BufReader::with_capacity(64 * 1024, stream));
    let mut buffer = FrameBuffer::new(FRAME_SIZE)?;
    let mut inflight: Vec<u64> = Vec::with_capacity(max_inflight);
    let mut frames = 0u64;

    while let Some(chunk) = scheduler.next_chunk() {
        frames += send_chunk(&mut writer, &file, chunk, &mut buffer, &started)?;
        let current = SourceIdentity::from_metadata(&file.metadata().context("restat source")?)?;
        if current != expected_identity {
            bail!("source file changed during transfer");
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
    writer.shutdown(Shutdown::Write).ok();
    Ok(frames)
}

fn send_chunk(
    writer: &mut TcpStream,
    file: &File,
    chunk: Chunk,
    buffer: &mut FrameBuffer,
    started: &OnceLock<Instant>,
) -> Result<u64> {
    let mut sent = 0u64;
    let mut frames = 0u64;

    while sent < chunk.length as u64 {
        let length = (chunk.length as u64 - sent).min(FRAME_SIZE as u64) as usize;
        {
            let payload = buffer.payload_mut(length)?;
            read_exact_at(file, payload, chunk.offset + sent)?;
        }

        let checksum = checksum::frame_checksum(buffer.payload());
        let header = FrameHeader {
            frame_type: FrameType::ChunkData,
            chunk_id: chunk.id,
            offset: chunk.offset + sent,
            length: length as u32,
            checksum,
        };
        buffer.set_header(&header)?;

        started.get_or_init(Instant::now);
        writer
            .write_all(buffer.as_wire())
            .context("write chunk frame")?;

        sent += length as u64;
        frames += 1;
    }

    Ok(frames)
}

fn read_acks(
    reader: &mut FrameReader<BufReader<TcpStream>>,
    inflight: &mut Vec<u64>,
    min_acks: usize,
) -> Result<()> {
    let mut acks = 0usize;
    while acks < min_acks {
        let frame = reader
            .next_frame()?
            .ok_or_else(|| anyhow!("connection closed before ACK_COMMIT"))?;
        if frame.header.frame_type != FrameType::AckCommit {
            bail!("expected ACK_COMMIT, got {:?}", frame.header.frame_type);
        }
        if frame.header.chunk_id != 0 || frame.header.offset != 0 {
            bail!("ACK_COMMIT must use chunk_id=0 and offset=0");
        }

        let ids = frame::decode_ack_commit(frame.payload)?;
        if ids.is_empty() {
            bail!("ACK_COMMIT contained no chunk ids");
        }
        for id in ids {
            let position = inflight
                .iter()
                .position(|inflight_id| *inflight_id == id)
                .ok_or_else(|| anyhow!("ACK_COMMIT for unknown chunk {id}"))?;
            inflight.remove(position);
            acks += 1;
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Local experiment driver
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
struct ReadyInfo {
    port: u16,
    bitmap_hex: Option<String>,
    completed_chunks: u64,
    total_chunks: u64,
}

fn run_local(args: LocalArgs) -> Result<()> {
    validate_connections(args.connections)?;
    validate_inflight(args.inflight)?;
    validate_checkpoint(args.checkpoint_bytes, args.checkpoint_interval_ms)?;

    let file = std::fs::canonicalize(&args.file)
        .with_context(|| format!("canonicalize {}", args.file.display()))?;
    let metadata = std::fs::metadata(&file).context("stat source")?;
    let size = metadata.len();
    let source = SourceIdentity::from_metadata(&metadata)?;
    let plan = plan_for(size, args.chunk_size)?;

    let explicit_out = args.out.is_some();
    let out = args.out.clone().unwrap_or_else(temp_out_path);
    if explicit_out && out.exists() {
        let out_canonical = std::fs::canonicalize(&out)
            .with_context(|| format!("canonicalize output {}", out.display()))?;
        if out_canonical == file {
            bail!(
                "source and output are the same file: {}",
                out_canonical.display()
            );
        }
    }
    if args.crash_at_percent.is_some() && explicit_out && out.exists() && !args.overwrite {
        bail!(
            "crash test needs a clean destination: remove {} or pass --overwrite",
            out.display()
        );
    }

    let checkpoint_bytes = if args.crash_at_percent.is_some() {
        args.checkpoint_bytes
            .min((size / DEFAULT_CRASH_CHECKPOINT_DIVISOR).max(1024 * 1024))
    } else {
        args.checkpoint_bytes
    };

    let exe = std::env::current_exe().context("locate current executable")?;
    let wall_started = Instant::now();
    let sender_json: Value;

    if let Some(percent) = args.crash_at_percent {
        let (mut receiver, mut receiver_lines, ready) =
            spawn_receiver(&exe, &out, size, &source, &args, checkpoint_bytes, true)?;
        check_ready(&ready, plan)?;
        if ready.completed_chunks != 0 {
            let _ = receiver.kill();
            let _ = receiver.wait();
            bail!(
                "fresh crash pass unexpectedly resumed {} chunks",
                ready.completed_chunks
            );
        }
        let connect = format!("127.0.0.1:{}", ready.port);
        let mut sender = Command::new(&exe)
            .arg("sender")
            .arg("--connect")
            .arg(&connect)
            .arg("--file")
            .arg(&file)
            .arg("--connections")
            .arg(args.connections.to_string())
            .arg("--chunk-size")
            .arg(args.chunk_size.to_string())
            .arg("--inflight")
            .arg(args.inflight.to_string())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .context("spawn sender for crash pass")?;

        let target_chunks = (plan.chunk_count() * percent as u64).div_ceil(100).max(1);
        let meta_path = append_suffix(&out, ".qsync.meta");
        let deadline = Instant::now() + Duration::from_secs(120);
        let mut killed = false;
        loop {
            if let Some((done, _total, _bytes)) = read_meta_progress(&meta_path)? {
                if done >= target_chunks {
                    let _ = receiver.kill();
                    let _ = sender.kill();
                    killed = true;
                    break;
                }
            }
            if sender.try_wait()?.is_some() {
                break;
            }
            if Instant::now() >= deadline {
                let _ = receiver.kill();
                let _ = sender.kill();
                bail!("timed out waiting for crash target {percent}%");
            }
            thread::sleep(Duration::from_millis(10));
        }

        let receiver_status = receiver.wait().context("wait crashed receiver")?;
        let _ = drain_lines(&mut receiver_lines);
        let sender_output = sender.wait_with_output().context("wait crashed sender")?;
        if !killed {
            bail!(
                "sender finished before crash target (receiver exit {receiver_status}); use a larger file or smaller --checkpoint-bytes"
            );
        }

        let (committed_chunks, _total, committed_bytes) = read_meta_progress(&meta_path)?
            .ok_or_else(|| anyhow!("meta disappeared during the crash pass"))?;
        if committed_chunks == 0 {
            bail!("crash happened before the first checkpoint; no resume state");
        }

        let crash_info = Some(json!({
            "percent": percent,
            "target_chunks": target_chunks,
            "committed_chunks": committed_chunks,
            "committed_bytes": committed_bytes,
            "receiver_exit": receiver_status.to_string(),
            "sender_exit": sender_output.status.to_string(),
        }));

        let (mut receiver, mut receiver_lines, ready) = spawn_receiver(
            &exe,
            &out,
            size,
            &source,
            &args,
            checkpoint_bytes,
            args.overwrite,
        )?;
        check_ready(&ready, plan)?;
        if ready.completed_chunks != committed_chunks {
            let _ = receiver.kill();
            let _ = receiver.wait();
            bail!(
                "resume bitmap has {} chunks, crash checkpoint had {committed_chunks}",
                ready.completed_chunks
            );
        }
        let connect = format!("127.0.0.1:{}", ready.port);
        let sender_args = SenderCommandArgs {
            connect: &connect,
            file: &file,
            connections: args.connections,
            chunk_size: args.chunk_size,
            inflight: args.inflight,
            resume_bitmap: ready.bitmap_hex.as_deref(),
        };
        let sender_output = run_sender_command(&exe, sender_args)?;
        if !sender_output.status.success() {
            let _ = receiver.kill();
            let _ = receiver.wait();
            bail!("resume sender failed with status {}", sender_output.status);
        }
        sender_json =
            serde_json::from_slice(&sender_output.stdout).context("parse resume sender JSON")?;
        let receiver_json = finish_receiver(&mut receiver, &mut receiver_lines)?;

        verify_local(&file, &out, size, plan, &args, &receiver_json)?;
        let local_json = local_report(
            &file,
            &out,
            size,
            &args,
            checkpoint_bytes,
            wall_started.elapsed(),
            &sender_json,
            &receiver_json,
            crash_info.as_ref(),
        )?;
        println!("{local_json}");
    } else {
        let (mut receiver, mut receiver_lines, ready) = spawn_receiver(
            &exe,
            &out,
            size,
            &source,
            &args,
            checkpoint_bytes,
            args.overwrite,
        )?;
        check_ready(&ready, plan)?;
        let connect = format!("127.0.0.1:{}", ready.port);
        let sender_args = SenderCommandArgs {
            connect: &connect,
            file: &file,
            connections: args.connections,
            chunk_size: args.chunk_size,
            inflight: args.inflight,
            resume_bitmap: ready.bitmap_hex.as_deref(),
        };
        let sender_output = run_sender_command(&exe, sender_args)?;
        if !sender_output.status.success() {
            let _ = receiver.kill();
            let _ = receiver.wait();
            bail!("sender failed with status {}", sender_output.status);
        }
        sender_json = serde_json::from_slice(&sender_output.stdout).context("parse sender JSON")?;
        let receiver_json = finish_receiver(&mut receiver, &mut receiver_lines)?;

        verify_local(&file, &out, size, plan, &args, &receiver_json)?;
        let local_json = local_report(
            &file,
            &out,
            size,
            &args,
            checkpoint_bytes,
            wall_started.elapsed(),
            &sender_json,
            &receiver_json,
            None,
        )?;
        println!("{local_json}");
    }

    if !explicit_out && !args.keep {
        let _ = std::fs::remove_file(&out);
    }
    Ok(())
}

struct SenderCommandArgs<'a> {
    connect: &'a str,
    file: &'a Path,
    connections: usize,
    chunk_size: u64,
    inflight: usize,
    resume_bitmap: Option<&'a str>,
}

fn spawn_receiver(
    exe: &Path,
    out: &Path,
    size: u64,
    source: &SourceIdentity,
    args: &LocalArgs,
    checkpoint_bytes: u64,
    overwrite: bool,
) -> Result<(Child, std::io::Lines<BufReader<ChildStdout>>, ReadyInfo)> {
    let mut command = Command::new(exe);
    command
        .arg("receiver")
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--out")
        .arg(out)
        .arg("--size")
        .arg(size.to_string())
        .arg("--connections")
        .arg(args.connections.to_string())
        .arg("--chunk-size")
        .arg(args.chunk_size.to_string())
        .arg("--checkpoint-bytes")
        .arg(checkpoint_bytes.to_string())
        .arg("--checkpoint-interval-ms")
        .arg(args.checkpoint_interval_ms.to_string())
        .arg("--source-size")
        .arg(source.size.to_string())
        .arg("--source-mtime-ns")
        .arg(source.mtime_ns.to_string())
        .arg("--source-ino")
        .arg(source.ino.to_string())
        .arg("--source-dev")
        .arg(source.dev.to_string())
        .args(if overwrite {
            vec!["--overwrite"]
        } else {
            Vec::new()
        })
        .args(if args.no_verify {
            vec!["--skip-file-hash"]
        } else {
            Vec::new()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit());
    let mut child = command.spawn().context("spawn receiver")?;
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("receiver stdout unavailable"))?;
    let mut lines = BufReader::new(stdout).lines();
    let line = lines
        .next()
        .ok_or_else(|| anyhow!("receiver exited before READY"))??;
    let ready = parse_ready(&line)?;
    Ok((child, lines, ready))
}

fn parse_ready(line: &str) -> Result<ReadyInfo> {
    let mut parts = line.split_whitespace();
    if parts.next() != Some("READY") {
        bail!("bad READY line: {line:?}");
    }
    let port = parts
        .next()
        .ok_or_else(|| anyhow!("READY missing port"))?
        .parse::<u16>()
        .context("parse READY port")?;
    let bitmap_hex = match parts.next() {
        None | Some("-") => None,
        Some(value) => Some(value.to_string()),
    };
    let completed_chunks = parts
        .next()
        .ok_or_else(|| anyhow!("READY missing completed count"))?
        .parse::<u64>()
        .context("parse READY completed count")?;
    let total_chunks = parts
        .next()
        .ok_or_else(|| anyhow!("READY missing total count"))?
        .parse::<u64>()
        .context("parse READY total count")?;
    Ok(ReadyInfo {
        port,
        bitmap_hex,
        completed_chunks,
        total_chunks,
    })
}

fn check_ready(ready: &ReadyInfo, plan: ChunkPlan) -> Result<()> {
    if ready.total_chunks != plan.chunk_count() {
        bail!(
            "receiver reports {} chunks, expected {}",
            ready.total_chunks,
            plan.chunk_count()
        );
    }
    if ready.completed_chunks > ready.total_chunks {
        bail!(
            "receiver reports {} completed chunks of {}",
            ready.completed_chunks,
            ready.total_chunks
        );
    }
    Ok(())
}

fn run_sender_command(exe: &Path, args: SenderCommandArgs<'_>) -> Result<std::process::Output> {
    let mut command = Command::new(exe);
    command
        .arg("sender")
        .arg("--connect")
        .arg(args.connect)
        .arg("--file")
        .arg(args.file)
        .arg("--connections")
        .arg(args.connections.to_string())
        .arg("--chunk-size")
        .arg(args.chunk_size.to_string())
        .arg("--inflight")
        .arg(args.inflight.to_string());
    if let Some(bitmap) = args.resume_bitmap {
        command.arg("--resume-bitmap").arg(bitmap);
    }
    command
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .output()
        .context("run sender")
}

fn finish_receiver(
    receiver: &mut Child,
    receiver_lines: &mut std::io::Lines<BufReader<ChildStdout>>,
) -> Result<Value> {
    let receiver_json = drain_lines(receiver_lines)?;
    let status = receiver.wait().context("wait receiver")?;
    if !status.success() {
        bail!("receiver failed with status {status}");
    }
    receiver_json.ok_or_else(|| anyhow!("receiver did not report JSON"))
}

fn drain_lines(lines: &mut std::io::Lines<BufReader<ChildStdout>>) -> Result<Option<Value>> {
    let mut last = None;
    for line in lines {
        let line = line.context("read receiver stdout")?;
        if let Ok(value) = serde_json::from_str::<Value>(&line) {
            last = Some(value);
        }
    }
    Ok(last)
}

#[allow(clippy::too_many_arguments)]
fn local_report(
    file: &Path,
    out: &Path,
    size: u64,
    args: &LocalArgs,
    checkpoint_bytes: u64,
    wall: Duration,
    sender: &Value,
    receiver: &Value,
    crash: Option<&Value>,
) -> Result<Value> {
    let output_size = std::fs::metadata(out)
        .with_context(|| format!("stat output {}", out.display()))?
        .len();
    Ok(json!({
        "role": "local",
        "file": file.display().to_string(),
        "out": out.display().to_string(),
        "size": size,
        "connections": args.connections,
        "chunk_size": args.chunk_size,
        "inflight": args.inflight,
        "checkpoint_bytes": checkpoint_bytes,
        "wall_ms": duration_ms(wall),
        "output_size_ok": output_size == size,
        "crash": crash,
        "sender": sender,
        "receiver": receiver,
    }))
}

fn verify_local(
    file: &Path,
    out: &Path,
    size: u64,
    plan: ChunkPlan,
    args: &LocalArgs,
    receiver: &Value,
) -> Result<()> {
    let output_size = std::fs::metadata(out)
        .with_context(|| format!("stat output {}", out.display()))?
        .len();
    if output_size != size {
        bail!("output size {output_size} != source size {size}");
    }
    if args.no_verify {
        return Ok(());
    }

    let (source_hash, source_chunk_hashes) = source_hashes(file, plan)?;
    let source_hash_hex = hex::encode(source_hash);
    let receiver_hash_hex = receiver
        .get("file_hash")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow!("receiver JSON missing file_hash"))?;
    if source_hash_hex != receiver_hash_hex {
        bail!("output BLAKE3 does not match source");
    }

    let expected_hashes: Vec<String> = source_chunk_hashes.iter().map(hex::encode).collect();
    let actual_hashes_json = receiver
        .get("chunk_hashes")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("receiver JSON missing chunk_hashes"))?;
    let actual_hashes: Option<Vec<&str>> = actual_hashes_json.iter().map(Value::as_str).collect();
    let actual_hashes =
        actual_hashes.ok_or_else(|| anyhow!("receiver chunk_hashes contains a non-string"))?;
    if actual_hashes.len() != expected_hashes.len()
        || actual_hashes
            .iter()
            .zip(expected_hashes.iter())
            .any(|(actual, expected)| *actual != expected.as_str())
    {
        bail!("receiver chunk hashes do not match source");
    }
    Ok(())
}

fn source_hashes(path: &Path, plan: ChunkPlan) -> Result<([u8; 32], Vec<[u8; 32]>)> {
    let file = File::open(path).with_context(|| format!("open source {}", path.display()))?;
    let mut whole = blake3::Hasher::new();
    let mut buf = vec![0u8; FRAME_SIZE];
    let mut hashes = Vec::with_capacity(plan.chunk_count() as usize);

    for chunk in plan.iter() {
        let mut hasher = ChunkHasher::new();
        let mut offset = 0u64;
        while offset < chunk.length as u64 {
            let length = (chunk.length as u64 - offset).min(FRAME_SIZE as u64) as usize;
            read_exact_at(&file, &mut buf[..length], chunk.offset + offset)?;
            whole.update(&buf[..length]);
            let checksum = checksum::frame_checksum(&buf[..length]);
            hasher.update_frame(&checksum);
            offset += length as u64;
        }
        hashes.push(hasher.finalize());
    }
    Ok((*whole.finalize().as_bytes(), hashes))
}

fn read_meta_progress(path: &Path) -> Result<Option<(u64, u64, u64)>> {
    match std::fs::read(path) {
        Ok(bytes) => {
            let meta = TransferMeta::decode(&bytes)
                .with_context(|| format!("decode progress meta {}", path.display()))?;
            let mut completed_bytes = 0u64;
            for chunk_id in 0..meta.chunk_count {
                if meta.is_chunk_committed(chunk_id)? {
                    let offset = chunk_id * meta.chunk_size as u64;
                    completed_bytes += meta
                        .file_size
                        .saturating_sub(offset)
                        .min(meta.chunk_size as u64);
                }
            }
            Ok(Some((
                meta.completed_chunks(),
                meta.chunk_count,
                completed_bytes,
            )))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(err) => Err(err).with_context(|| format!("read progress meta {}", path.display())),
    }
}

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn plan_for(size: u64, chunk_size: u64) -> Result<ChunkPlan> {
    if chunk_size == 0 {
        bail!("chunk size must be > 0");
    }
    if chunk_size > 64 * 1024 * 1024 {
        bail!("chunk size must be <= 64MiB");
    }
    if chunk_size < FRAME_SIZE as u64 {
        bail!("chunk size must be >= 1MiB");
    }
    if chunk_size % FRAME_SIZE as u64 != 0 {
        bail!("chunk size must be a multiple of 1MiB");
    }
    let chunk_size =
        u32::try_from(chunk_size).map_err(|_| anyhow!("chunk size does not fit in u32"))?;
    Ok(ChunkPlan::new(size, chunk_size)?)
}

fn validate_connections(connections: usize) -> Result<()> {
    if !(1..=32).contains(&connections) {
        bail!("connections must be in 1..=32");
    }
    Ok(())
}

fn validate_inflight(inflight: usize) -> Result<()> {
    if !(1..=64).contains(&inflight) {
        bail!("inflight must be in 1..=64");
    }
    Ok(())
}

fn validate_checkpoint(bytes: u64, interval_ms: u64) -> Result<()> {
    if bytes == 0 {
        bail!("checkpoint bytes must be > 0");
    }
    if interval_ms == 0 {
        bail!("checkpoint interval must be > 0");
    }
    Ok(())
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    if !parent.is_dir() {
        bail!("parent directory {} does not exist", parent.display());
    }
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            bail!("refusing symlink {}", path.display())
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err).with_context(|| format!("stat {}", path.display())),
    }
}

fn fsync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let dir = File::open(parent).with_context(|| format!("open directory {}", parent.display()))?;
    dir.sync_all()
        .with_context(|| format!("fsync directory {}", parent.display()))
}

fn write_meta_atomic(meta_path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = append_suffix(meta_path, ".tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&tmp)
        .with_context(|| format!("create {}", tmp.display()))?;
    file.write_all(bytes)
        .with_context(|| format!("write {}", tmp.display()))?;
    file.sync_all()
        .with_context(|| format!("fsync {}", tmp.display()))?;
    drop(file);
    std::fs::rename(&tmp, meta_path)
        .with_context(|| format!("rename {} -> {}", tmp.display(), meta_path.display()))?;
    fsync_parent(meta_path)
}

fn clean_residuals(paths: ReceiverPaths<'_>) -> Result<()> {
    for path in [paths.part, paths.meta, paths.meta_tmp] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(err).with_context(|| format!("remove {}", path.display()));
            }
        }
    }
    fsync_parent(paths.dest)
}

fn random_transfer_id() -> Result<[u8; 16]> {
    let mut id = [0u8; 16];
    File::open("/dev/urandom")
        .context("open /dev/urandom")?
        .read_exact(&mut id)
        .context("read /dev/urandom")?;
    Ok(id)
}

fn duration_ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

fn throughput_mib_s(bytes: u64, duration: Duration) -> f64 {
    if duration.is_zero() {
        return 0.0;
    }
    bytes as f64 / (1024.0 * 1024.0) / duration.as_secs_f64()
}

fn temp_out_path() -> PathBuf {
    let pid = std::process::id();
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    std::env::temp_dir().join(format!("qsync-m3-{pid}-{nanos}.bin"))
}

fn parse_size(input: &str) -> std::result::Result<u64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty size".into());
    }

    let upper = trimmed.to_ascii_uppercase();
    let (number, multiplier) = if let Some(value) = upper.strip_suffix("TIB") {
        (value, 1024u64.pow(4))
    } else if let Some(value) = upper.strip_suffix("GIB") {
        (value, 1024u64.pow(3))
    } else if let Some(value) = upper.strip_suffix("MIB") {
        (value, 1024u64.pow(2))
    } else if let Some(value) = upper.strip_suffix("KIB") {
        (value, 1024u64)
    } else if let Some(value) = upper.strip_suffix("TB") {
        (value, 1000u64.pow(4))
    } else if let Some(value) = upper.strip_suffix("GB") {
        (value, 1000u64.pow(3))
    } else if let Some(value) = upper.strip_suffix("MB") {
        (value, 1000u64.pow(2))
    } else if let Some(value) = upper.strip_suffix("KB") {
        (value, 1000u64)
    } else if let Some(value) = upper.strip_suffix('T') {
        (value, 1024u64.pow(4))
    } else if let Some(value) = upper.strip_suffix('G') {
        (value, 1024u64.pow(3))
    } else if let Some(value) = upper.strip_suffix('M') {
        (value, 1024u64.pow(2))
    } else if let Some(value) = upper.strip_suffix('K') {
        (value, 1024u64)
    } else if let Some(value) = upper.strip_suffix('B') {
        (value, 1)
    } else {
        (upper.as_str(), 1)
    };

    let number = number
        .trim()
        .parse::<u64>()
        .map_err(|err| format!("invalid size {input:?}: {err}"))?;
    number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("size {input:?} overflows u64"))
}
