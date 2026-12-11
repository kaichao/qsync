//! M1: raw multi-connection TCP throughput prototype.
//!
//! No SSH, no checkpoint, no hashing. Two roles:
//!   receiver: listen, write frames at offsets, report throughput
//!   sender:   read a file, dispatch chunks to N TCP connections
//!   local:    spawn both processes, run once, print one JSON result
//!
//! This is intentionally standalone (std + threads, no qsync-core) so it can
//! measure the raw TCP/file path before core abstractions exist.

use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand};
use serde_json::{Value, json};

const HEADER_LEN: usize = 12; // offset u64 + length u32, big-endian
const MAX_FRAME_LEN: usize = 64 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(name = "m1-tcp", about = "qsync M1 raw multi-connection TCP prototype")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Receiver: listen for N connections and write frames at offsets.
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
    /// Frame payload buffer size, e.g. 1MiB.
    #[arg(long, default_value = "1MiB", value_parser = parse_size)]
    buffer_size: u64,
    /// Chunk size, e.g. 16MiB.
    #[arg(long, default_value = "16MiB", value_parser = parse_size)]
    chunk_size: u64,
}

#[derive(Debug, clap::Args)]
struct LocalArgs {
    /// Source file.
    #[arg(long)]
    file: PathBuf,
    /// Number of data connections.
    #[arg(long, default_value_t = 8)]
    connections: usize,
    /// Frame payload buffer size, e.g. 1MiB.
    #[arg(long, default_value = "1MiB", value_parser = parse_size)]
    buffer_size: u64,
    /// Chunk size, e.g. 16MiB.
    #[arg(long, default_value = "16MiB", value_parser = parse_size)]
    chunk_size: u64,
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
        eprintln!("m1-tcp: {err:#}");
        std::process::exit(1);
    }
}

fn run_receiver(args: ReceiverArgs) -> Result<()> {
    validate_connections(args.connections)?;

    let listener =
        TcpListener::bind(args.bind.as_str()).with_context(|| format!("bind {}", args.bind))?;
    let local_addr = listener.local_addr().context("get local address")?;

    let file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&args.out)
        .with_context(|| format!("open output {}", args.out.display()))?;
    file.set_len(args.size).context("preallocate output")?;
    let file = Arc::new(file);

    let total = Arc::new(AtomicU64::new(0));
    let started = Arc::new(OnceLock::new());

    println!("READY {}", local_addr.port());
    io::stdout().flush().context("flush READY")?;

    let mut handles = Vec::with_capacity(args.connections);
    for _ in 0..args.connections {
        let (stream, _peer) = listener.accept().context("accept data connection")?;
        let file = Arc::clone(&file);
        let total = Arc::clone(&total);
        let started = Arc::clone(&started);
        let size = args.size;
        handles.push(thread::spawn(move || {
            handle_receiver_conn(stream, file, total, started, size)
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

    let bytes = total.load(Ordering::Relaxed);
    if bytes != args.size {
        bail!("received {bytes} bytes, expected {}", args.size);
    }

    let data_elapsed = started.get().map(|t| t.elapsed()).unwrap_or(Duration::ZERO);
    let sync_started = Instant::now();
    file.sync_all().context("fsync output")?;
    let sync_elapsed = sync_started.elapsed();

    println!(
        "{}",
        json!({
            "role": "receiver",
            "out": args.out.display().to_string(),
            "bytes": bytes,
            "connections": args.connections,
            "elapsed_ms": duration_ms(data_elapsed),
            "sync_ms": duration_ms(sync_elapsed),
            "throughput_mib_s": throughput_mib_s(bytes, data_elapsed),
        })
    );
    Ok(())
}

fn handle_receiver_conn(
    stream: TcpStream,
    file: Arc<File>,
    total: Arc<AtomicU64>,
    started: Arc<OnceLock<Instant>>,
    size: u64,
) -> Result<()> {
    stream.set_nodelay(true).ok();
    let mut reader = BufReader::with_capacity(64 * 1024, stream);
    let mut buf: Vec<u8> = Vec::new();

    loop {
        let mut header = [0u8; HEADER_LEN];
        match reader.read_exact(&mut header) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof => break,
            Err(err) => return Err(err).context("read frame header"),
        }

        let offset = u64::from_be_bytes(header[0..8].try_into().unwrap());
        let len = u32::from_be_bytes(header[8..12].try_into().unwrap()) as usize;

        if len == 0 {
            break; // DONE
        }
        if len > MAX_FRAME_LEN {
            bail!("frame too large: {len} bytes");
        }
        let end = offset
            .checked_add(len as u64)
            .ok_or_else(|| anyhow!("frame offset overflow"))?;
        if end > size {
            bail!("frame out of range: offset={offset} len={len} size={size}");
        }

        buf.resize(len, 0);
        reader.read_exact(&mut buf).context("read frame payload")?;
        write_all_at(&file, &buf, offset)?;
        total.fetch_add(len as u64, Ordering::Relaxed);
        started.get_or_init(Instant::now);
    }

    Ok(())
}

fn run_sender(args: SenderArgs) -> Result<()> {
    validate_connections(args.connections)?;
    validate_buffer(args.buffer_size)?;
    if args.chunk_size == 0 {
        bail!("chunk size must be > 0");
    }

    let file =
        File::open(&args.file).with_context(|| format!("open source {}", args.file.display()))?;
    let size = file.metadata().context("stat source")?.len();
    let file = Arc::new(file);

    let total_chunks = if size == 0 {
        0
    } else {
        (size - 1) / args.chunk_size + 1
    };
    let next = Arc::new(AtomicU64::new(0));
    let started = Arc::new(OnceLock::new());

    let mut handles = Vec::with_capacity(args.connections);
    for _ in 0..args.connections {
        let stream = TcpStream::connect(args.connect.as_str())
            .with_context(|| format!("connect {}", args.connect))?;
        stream.set_nodelay(true).ok();

        let file = Arc::clone(&file);
        let next = Arc::clone(&next);
        let started = Arc::clone(&started);
        let buffer_size = args.buffer_size;
        let chunk_size = args.chunk_size;

        handles.push(thread::spawn(move || -> Result<()> {
            sender_worker(
                stream,
                file,
                next,
                started,
                size,
                chunk_size,
                buffer_size,
                total_chunks,
            )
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
                    first_err = Some(anyhow!("sender worker panicked"));
                }
            }
        }
    }
    if let Some(err) = first_err {
        return Err(err);
    }

    let elapsed = started.get().map(|t| t.elapsed()).unwrap_or(Duration::ZERO);

    println!(
        "{}",
        json!({
            "role": "sender",
            "file": args.file.display().to_string(),
            "bytes": size,
            "connections": args.connections,
            "buffer_size": args.buffer_size,
            "chunk_size": args.chunk_size,
            "total_chunks": total_chunks,
            "elapsed_ms": duration_ms(elapsed),
            "throughput_mib_s": throughput_mib_s(size, elapsed),
        })
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn sender_worker(
    mut stream: TcpStream,
    file: Arc<File>,
    next: Arc<AtomicU64>,
    started: Arc<OnceLock<Instant>>,
    size: u64,
    chunk_size: u64,
    buffer_size: u64,
    total_chunks: u64,
) -> Result<()> {
    let mut buf = vec![0u8; buffer_size as usize];

    loop {
        let id = next.fetch_add(1, Ordering::Relaxed);
        if id >= total_chunks {
            break;
        }

        let chunk_offset = id * chunk_size;
        let chunk_len = std::cmp::min(chunk_size, size - chunk_offset);
        let mut sent = 0u64;

        while sent < chunk_len {
            let n = std::cmp::min(buffer_size, chunk_len - sent) as usize;
            read_exact_at(&file, &mut buf[..n], chunk_offset + sent)?;

            let offset = chunk_offset + sent;
            let mut header = [0u8; HEADER_LEN];
            header[0..8].copy_from_slice(&offset.to_be_bytes());
            header[8..12].copy_from_slice(&(n as u32).to_be_bytes());

            stream.write_all(&header).context("write frame header")?;
            stream.write_all(&buf[..n]).context("write frame payload")?;

            sent += n as u64;
            started.get_or_init(Instant::now);
        }
    }

    stream
        .write_all(&[0u8; HEADER_LEN])
        .context("write DONE frame")?;
    stream.flush().context("flush data connection")?;
    stream.shutdown(Shutdown::Write).ok();
    Ok(())
}

fn run_local(args: LocalArgs) -> Result<()> {
    validate_connections(args.connections)?;
    validate_buffer(args.buffer_size)?;
    if args.chunk_size == 0 {
        bail!("chunk size must be > 0");
    }

    let file = std::fs::canonicalize(&args.file)
        .with_context(|| format!("canonicalize {}", args.file.display()))?;
    let size = std::fs::metadata(&file).context("stat source")?.len();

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
        .arg("--buffer-size")
        .arg(args.buffer_size.to_string())
        .arg("--chunk-size")
        .arg(args.chunk_size.to_string())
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

    let receiver_status = receiver.wait().context("wait receiver")?;
    let mut receiver_json: Option<Value> = None;
    for line in receiver_lines {
        let line = line.context("read receiver stdout")?;
        if let Ok(value) = serde_json::from_str::<Value>(&line) {
            receiver_json = Some(value);
        }
    }

    if !receiver_status.success() {
        bail!("receiver failed with status {receiver_status}");
    }

    let output_size = std::fs::metadata(&out)
        .with_context(|| format!("stat output {}", out.display()))?
        .len();
    let output_size_ok = output_size == size;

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
            "buffer_size": args.buffer_size,
            "chunk_size": args.chunk_size,
            "wall_ms": duration_ms(wall_elapsed),
            "output_size_ok": output_size_ok,
            "sender": sender_json,
            "receiver": receiver_json,
        })
    );

    if !output_size_ok {
        bail!("output size {output_size} != source size {size}");
    }
    Ok(())
}

fn validate_connections(connections: usize) -> Result<()> {
    if connections == 0 {
        bail!("connections must be > 0");
    }
    Ok(())
}

fn validate_buffer(buffer_size: u64) -> Result<()> {
    if buffer_size == 0 {
        bail!("buffer size must be > 0");
    }
    if buffer_size > MAX_FRAME_LEN as u64 {
        bail!("buffer size must be <= {MAX_FRAME_LEN} bytes");
    }
    Ok(())
}

fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> io::Result<()> {
    while !data.is_empty() {
        let written = file.write_at(data, offset)?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write_at returned 0",
            ));
        }
        offset += written as u64;
        data = &data[written..];
    }
    Ok(())
}

fn read_exact_at(file: &File, buf: &mut [u8], offset: u64) -> io::Result<()> {
    let mut filled = 0usize;
    while filled < buf.len() {
        let read = file.read_at(&mut buf[filled..], offset + filled as u64)?;
        if read == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "source file truncated",
            ));
        }
        filled += read;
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
    std::env::temp_dir().join(format!("qsync-m1-{pid}-{nanos}.bin"))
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
