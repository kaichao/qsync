//! M2: chunked, framed, checksummed transfer prototype built on qsync-core.
//!
//! What it adds over M1:
//!   - 56-byte frame header (chunk id, offset, length, BLAKE3 checksum)
//!   - frame-level BLAKE3 verification on receive
//!   - per-chunk hash built from frame checksums
//!   - ACK_COMMIT frames and a two-in-flight-chunk sender window
//!   - chunk scheduler and offset-based file I/O from qsync-core
//!
//! It has no SSH, no meta/checkpoint, and no resume. Receiver ACKs after the
//! data is written, not after fsync; durability is M3.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use qsync_core::buffer::FrameBuffer;
use qsync_core::checksum::{self, ChunkHasher};
use qsync_core::chunk::{Chunk, ChunkPlan};
use qsync_core::config::MAX_INFLIGHT_CHUNKS_PER_WORKER;
use qsync_core::fileio::{preallocate, read_exact_at, write_all_at};
use qsync_core::protocol::frame::{self, FrameHeader, FrameReader, FrameType, MAX_FRAME_PAYLOAD};
use qsync_core::scheduler::ChunkScheduler;
use serde_json::{Value, json};

const FRAME_SIZE: usize = MAX_FRAME_PAYLOAD;

#[derive(Debug, Parser)]
#[command(name = "m2-chunk", about = "qsync M2 chunk/frame/checksum prototype")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Receiver: accept N connections, verify frames, write at offsets.
    Receiver(ReceiverArgs),
    /// Sender: read a file and dispatch chunks over N connections.
    Sender(SenderArgs),
    /// Local experiment: spawn receiver and sender as two processes.
    Local(LocalArgs),
}

#[derive(Debug, clap::Args)]
struct ReceiverArgs {
    /// Address to bind, e.g. 127.0.0.1:0.
    #[arg(long, default_value = "127.0.0.1:0")]
    bind: String,
    /// Output file.
    #[arg(long)]
    out: PathBuf,
    /// Expected file size in bytes.
    #[arg(long)]
    size: u64,
    /// Number of data connections to accept.
    #[arg(long, default_value_t = 8)]
    connections: usize,
    /// Chunk size, e.g. 16MiB.
    #[arg(long, default_value = "16MiB", value_parser = parse_size)]
    chunk_size: u64,
    /// Skip the post-transfer output file hash (prototype tuning).
    #[arg(long)]
    skip_file_hash: bool,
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
}

fn main() {
    let cli = Cli::parse();
    let result = match cli.cmd {
        Cmd::Receiver(args) => run_receiver(args),
        Cmd::Sender(args) => run_sender(args),
        Cmd::Local(args) => run_local(args),
    };

    if let Err(err) = result {
        eprintln!("m2-chunk: {err:#}");
        std::process::exit(1);
    }
}

// ---------------------------------------------------------------------------
// Receiver
// ---------------------------------------------------------------------------

const CHUNK_UNSEEN: u8 = 0;
const CHUNK_IN_PROGRESS: u8 = 1;
const CHUNK_DONE: u8 = 2;

struct ChunkTable {
    states: Vec<u8>,
    hashes: Vec<[u8; 32]>,
}

struct ReceiverState {
    plan: ChunkPlan,
    chunks: Mutex<ChunkTable>,
    bytes: AtomicU64,
    frames: AtomicU64,
}

impl ReceiverState {
    fn new(plan: ChunkPlan) -> Self {
        let count = plan.chunk_count() as usize;
        Self {
            plan,
            chunks: Mutex::new(ChunkTable {
                states: vec![CHUNK_UNSEEN; count],
                hashes: vec![[0u8; 32]; count],
            }),
            bytes: AtomicU64::new(0),
            frames: AtomicU64::new(0),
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
            CHUNK_DONE => bail!("duplicate chunk {} after completion", chunk.id),
            _ => unreachable!("invalid chunk state"),
        }
    }

    fn finish_chunk(&self, chunk: Chunk, hash: [u8; 32]) -> Result<()> {
        let mut table = self
            .chunks
            .lock()
            .map_err(|_| anyhow!("chunk table poisoned"))?;
        if table.states[chunk.id as usize] != CHUNK_IN_PROGRESS {
            bail!("chunk {} was not marked in progress", chunk.id);
        }
        table.states[chunk.id as usize] = CHUNK_DONE;
        table.hashes[chunk.id as usize] = hash;
        Ok(())
    }

    fn verify_complete(&self) -> Result<()> {
        let table = self
            .chunks
            .lock()
            .map_err(|_| anyhow!("chunk table poisoned"))?;
        if let Some(id) = table.states.iter().position(|&state| state != CHUNK_DONE) {
            bail!("chunk {id} was not completed");
        }

        let bytes = self.bytes.load(Ordering::Relaxed);
        if bytes != self.plan.file_size() {
            bail!("received {bytes} bytes, expected {}", self.plan.file_size());
        }
        Ok(())
    }

    fn chunk_hashes(&self) -> Result<Vec<[u8; 32]>> {
        let table = self
            .chunks
            .lock()
            .map_err(|_| anyhow!("chunk table poisoned"))?;
        Ok(table.hashes.clone())
    }
}

fn run_receiver(args: ReceiverArgs) -> Result<()> {
    validate_connections(args.connections)?;
    let plan = plan_for(args.size, args.chunk_size)?;

    let listener =
        TcpListener::bind(args.bind.as_str()).with_context(|| format!("bind {}", args.bind))?;
    let local_addr = listener.local_addr().context("get local address")?;

    let file = OpenOptions::new()
        .create(true)
        .read(true)
        .write(true)
        .truncate(true)
        .open(&args.out)
        .with_context(|| format!("open output {}", args.out.display()))?;
    preallocate(&file, args.size)?;
    let file = Arc::new(file);
    let state = Arc::new(ReceiverState::new(plan));
    let started = Arc::new(OnceLock::new());

    println!("READY {}", local_addr.port());
    io::stdout().flush().context("flush READY")?;

    let mut handles = Vec::with_capacity(args.connections);
    for _ in 0..args.connections {
        let (stream, _peer) = listener.accept().context("accept data connection")?;
        let file = Arc::clone(&file);
        let state = Arc::clone(&state);
        let started = Arc::clone(&started);
        handles.push(thread::spawn(move || {
            handle_receiver_conn(stream, file, state, started)
        }));
    }

    let mut first_err: Option<anyhow::Error> = None;
    for handle in handles {
        match handle.join() {
            Ok(Ok(())) => {}
            Ok(Err(err)) => {
                if first_err.is_none() {
                    first_err = Some(err);
                }
            }
            Err(_) => {
                if first_err.is_none() {
                    first_err = Some(anyhow!("receiver worker panicked"));
                }
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }

    state.verify_complete()?;

    let bytes = state.bytes.load(Ordering::Relaxed);
    let frames = state.frames.load(Ordering::Relaxed);
    let data_elapsed = started
        .get()
        .map(|time| time.elapsed())
        .unwrap_or(Duration::ZERO);
    let sync_started = Instant::now();
    file.sync_all().context("fsync output")?;
    let sync_elapsed = sync_started.elapsed();
    let file_hash = if args.skip_file_hash {
        None
    } else {
        Some(checksum::hash_file(&args.out).context("hash output")?)
    };
    let chunk_hashes = state.chunk_hashes()?;

    println!(
        "{}",
        json!({
            "role": "receiver",
            "out": args.out.display().to_string(),
            "bytes": bytes,
            "frames": frames,
            "chunks": plan.chunk_count(),
            "connections": args.connections,
            "chunk_size": args.chunk_size,
            "elapsed_ms": duration_ms(data_elapsed),
            "sync_ms": duration_ms(sync_elapsed),
            "throughput_mib_s": throughput_mib_s(bytes, data_elapsed),
            "file_hash": file_hash.map(hex::encode),
            "chunk_hashes": chunk_hashes
                .iter()
                .map(hex::encode)
                .collect::<Vec<_>>(),
        })
    );
    Ok(())
}

struct OpenChunk {
    chunk: Chunk,
    next_offset: u64,
    hasher: ChunkHasher,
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
    let mut current: Option<OpenChunk> = None;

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
            Some(open) if open.chunk.id != chunk.id => bail!(
                "chunk {} ended early at offset {}; chunk {} arrived",
                open.chunk.id,
                open.next_offset,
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
                state.begin_chunk(chunk)?;
                current = Some(OpenChunk {
                    chunk,
                    next_offset: chunk.offset,
                    hasher: ChunkHasher::new(),
                });
            }
        }

        let open = current.as_mut().expect("current chunk");
        if frame.header.offset != open.next_offset {
            bail!(
                "chunk {} frame offset {} != expected {}",
                chunk.id,
                frame.header.offset,
                open.next_offset
            );
        }
        let chunk_end = open.chunk.offset + open.chunk.length as u64;
        let expected_len = (chunk_end - open.next_offset).min(FRAME_SIZE as u64) as usize;
        if frame.payload.len() != expected_len {
            bail!(
                "chunk {} frame length {} != expected {}",
                chunk.id,
                frame.payload.len(),
                expected_len
            );
        }

        write_all_at(&file, frame.payload, open.next_offset).context("write chunk frame")?;
        open.hasher.update_frame(&frame.header.checksum);
        open.next_offset += frame.payload.len() as u64;
        state
            .bytes
            .fetch_add(frame.payload.len() as u64, Ordering::Relaxed);
        state.frames.fetch_add(1, Ordering::Relaxed);
        started.get_or_init(Instant::now);

        if open.next_offset == chunk_end {
            let open = current.take().expect("completed chunk");
            let hash = open.hasher.finalize();
            state.finish_chunk(open.chunk, hash)?;

            let ack = frame::encode_ack_commit(&[open.chunk.id])?;
            frame::write_frame(&mut writer, FrameType::AckCommit, 0, 0, &ack)
                .context("write ACK_COMMIT")?;
        }
    }

    if let Some(open) = current {
        bail!(
            "chunk {} incomplete at offset {}, expected end {}",
            open.chunk.id,
            open.next_offset,
            open.chunk.offset + open.chunk.length as u64
        );
    }
    writer.flush().ok();
    Ok(())
}

// ---------------------------------------------------------------------------
// Sender
// ---------------------------------------------------------------------------

fn run_sender(args: SenderArgs) -> Result<()> {
    validate_connections(args.connections)?;
    validate_inflight(args.inflight)?;

    let file =
        File::open(&args.file).with_context(|| format!("open source {}", args.file.display()))?;
    let size = file.metadata().context("stat source")?.len();
    let plan = plan_for(size, args.chunk_size)?;
    let file = Arc::new(file);
    let scheduler = Arc::new(ChunkScheduler::new(plan));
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

        handles.push(thread::spawn(move || {
            sender_worker(stream, file, scheduler, started, max_inflight)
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

    let elapsed = started
        .get()
        .map(|time| time.elapsed())
        .unwrap_or(Duration::ZERO);
    println!(
        "{}",
        json!({
            "role": "sender",
            "file": args.file.display().to_string(),
            "bytes": size,
            "frames": frames,
            "chunks": plan.chunk_count(),
            "connections": args.connections,
            "chunk_size": args.chunk_size,
            "elapsed_ms": duration_ms(elapsed),
            "throughput_mib_s": throughput_mib_s(size, elapsed),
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
) -> Result<u64> {
    let mut writer = stream.try_clone().context("clone data stream")?;
    let mut reader = FrameReader::new(BufReader::with_capacity(64 * 1024, stream));
    let mut buffer = FrameBuffer::new(FRAME_SIZE)?;
    let mut inflight: Vec<u64> = Vec::with_capacity(max_inflight);
    let mut frames = 0u64;

    while let Some(chunk) = scheduler.next_chunk() {
        frames += send_chunk(&mut writer, &file, chunk, &mut buffer, &started)?;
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

fn run_local(args: LocalArgs) -> Result<()> {
    validate_connections(args.connections)?;
    validate_inflight(args.inflight)?;

    let file = std::fs::canonicalize(&args.file)
        .with_context(|| format!("canonicalize {}", args.file.display()))?;
    let size = std::fs::metadata(&file).context("stat source")?.len();
    let plan = plan_for(size, args.chunk_size)?;

    let explicit_out = args.out.is_some();
    let out = args.out.clone().unwrap_or_else(temp_out_path);
    let exe = std::env::current_exe().context("locate current executable")?;

    let mut receiver = Command::new(&exe)
        .arg("receiver")
        .arg("--bind")
        .arg("127.0.0.1:0")
        .arg("--out")
        .arg(&out)
        .arg("--size")
        .arg(size.to_string())
        .arg("--connections")
        .arg(args.connections.to_string())
        .arg("--chunk-size")
        .arg(args.chunk_size.to_string())
        .args(if args.no_verify {
            vec!["--skip-file-hash"]
        } else {
            Vec::new()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .context("spawn receiver")?;

    let receiver_stdout = receiver
        .stdout
        .take()
        .ok_or_else(|| anyhow!("receiver stdout unavailable"))?;
    let mut receiver_lines = BufReader::new(receiver_stdout).lines();

    let ready = receiver_lines
        .next()
        .ok_or_else(|| anyhow!("receiver exited before READY"))??;
    let port = ready
        .strip_prefix("READY ")
        .ok_or_else(|| anyhow!("bad READY line: {ready:?}"))?
        .trim()
        .to_string();
    let connect = format!("127.0.0.1:{port}");

    let wall_started = Instant::now();
    let sender_output = Command::new(&exe)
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
        .output()
        .context("run sender")?;
    let wall_elapsed = wall_started.elapsed();

    if !sender_output.status.success() {
        let _ = receiver.kill();
        let _ = receiver.wait();
        bail!("sender failed with status {}", sender_output.status);
    }

    let sender_json: Value =
        serde_json::from_slice(&sender_output.stdout).context("parse sender JSON")?;

    // Drain receiver stdout before waiting so a large chunk-hash list cannot
    // fill the pipe and deadlock.
    let mut receiver_json: Option<Value> = None;
    for line in receiver_lines {
        let line = line.context("read receiver stdout")?;
        if let Ok(value) = serde_json::from_str::<Value>(&line) {
            receiver_json = Some(value);
        }
    }
    let receiver_status = receiver.wait().context("wait receiver")?;
    if !receiver_status.success() {
        bail!("receiver failed with status {receiver_status}");
    }
    let receiver_json = receiver_json.ok_or_else(|| anyhow!("receiver did not report JSON"))?;

    let output_size = std::fs::metadata(&out)
        .with_context(|| format!("stat output {}", out.display()))?
        .len();
    let output_size_ok = output_size == size;

    let (source_hash_hex, file_hash_ok, chunk_hashes_ok) = if args.no_verify {
        (None, None, None)
    } else {
        let (source_hash, source_chunk_hashes) = source_hashes(&file, plan)?;
        let source_hash_hex = hex::encode(source_hash);
        let receiver_hash_hex = receiver_json
            .get("file_hash")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow!("receiver JSON missing file_hash"))?;
        let file_hash_ok = source_hash_hex == receiver_hash_hex;

        let expected_hashes: Vec<String> = source_chunk_hashes.iter().map(hex::encode).collect();
        let actual_hashes_json = receiver_json
            .get("chunk_hashes")
            .and_then(Value::as_array)
            .ok_or_else(|| anyhow!("receiver JSON missing chunk_hashes"))?;
        let actual_hashes: Option<Vec<&str>> =
            actual_hashes_json.iter().map(Value::as_str).collect();
        let actual_hashes =
            actual_hashes.ok_or_else(|| anyhow!("receiver chunk_hashes contains a non-string"))?;
        let chunk_hashes_ok = actual_hashes.len() == expected_hashes.len()
            && actual_hashes
                .iter()
                .zip(expected_hashes.iter())
                .all(|(actual, expected)| *actual == expected.as_str());

        (
            Some(source_hash_hex),
            Some(file_hash_ok),
            Some(chunk_hashes_ok),
        )
    };

    if !explicit_out && !args.keep {
        let _ = std::fs::remove_file(&out);
    }

    println!(
        "{}",
        json!({
            "role": "local",
            "file": file.display().to_string(),
            "out": out.display().to_string(),
            "size": size,
            "connections": args.connections,
            "chunk_size": args.chunk_size,
            "inflight": args.inflight,
            "wall_ms": duration_ms(wall_elapsed),
            "output_size_ok": output_size_ok,
            "file_hash": source_hash_hex,
            "file_hash_ok": file_hash_ok,
            "chunk_hashes_ok": chunk_hashes_ok,
            "sender": sender_json,
            "receiver": receiver_json,
        })
    );

    if !output_size_ok {
        bail!("output size {output_size} != source size {size}");
    }
    if file_hash_ok == Some(false) {
        bail!("output BLAKE3 does not match source");
    }
    if chunk_hashes_ok == Some(false) {
        bail!("receiver chunk hashes do not match source");
    }
    Ok(())
}

/// Hash the source once: full-file BLAKE3 plus per-chunk hashes.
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
    std::env::temp_dir().join(format!("qsync-m2-{pid}-{nanos}.bin"))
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
