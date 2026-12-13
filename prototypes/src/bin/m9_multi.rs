//! M9 D1 prototype: multi-connection QUIC sharding.
//!
//! Each shard owns one OS thread, one current-thread Tokio runtime, one UDP
//! socket, one QUIC endpoint and one connection. Streams are distributed
//! across shards; frames are striped over the global stream set. Experiment
//! only: no resume, checkpoint, ACK or SSH control plane.
//!
//! Build with `--features m9`; the feature keeps quinn out of default and
//! release builds.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand, ValueEnum};
use qsync_core::checksum;
use qsync_core::protocol::frame::{FRAME_HEADER_LEN, FrameHeader, FrameType, MAX_FRAME_PAYLOAD};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::rustls;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};

const ALPN: &[u8] = b"qsync/1";
const FRAME_PAYLOAD: usize = MAX_FRAME_PAYLOAD;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
const STREAM_ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);
const OK_TIMEOUT: Duration = Duration::from_secs(300);
const BARRIER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Parser)]
#[command(
    name = "m9-multi",
    about = "qsync M9 D1 multi-connection QUIC prototype"
)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Receive frames over N connections and write them at their offsets.
    Server(ServerArgs),
    /// Send a file over N connections as 56 B frames.
    Client(ClientArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Cc {
    Bbr,
    Cubic,
}

impl Cc {
    fn as_str(self) -> &'static str {
        match self {
            Cc::Bbr => "bbr",
            Cc::Cubic => "cubic",
        }
    }
}

#[derive(Debug, clap::Args)]
struct ServerArgs {
    /// UDP listen address; connection i uses port + i.
    #[arg(long, default_value = "0.0.0.0:4433")]
    listen: SocketAddr,
    /// Expected payload bytes; OK is sent per connection after its streams.
    #[arg(long)]
    expect_bytes: u64,
    /// Output file; payloads are written at their frame offsets.
    #[arg(long)]
    output: PathBuf,
    /// Total number of bidirectional streams across all connections.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u64).range(1..=64))]
    streams: u64,
    /// Number of independent QUIC connections.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=32))]
    connections: u64,
    /// Congestion control algorithm.
    #[arg(long, value_enum, default_value = "bbr")]
    cc: Cc,
    /// UDP socket buffer per connection, in MiB.
    #[arg(long, default_value_t = 32, value_parser = clap::value_parser!(u64).range(1..=512))]
    udp_buffer_mib: u64,
}

#[derive(Debug, clap::Args)]
struct ClientArgs {
    /// Server base address; connection i uses port + i.
    #[arg(long)]
    connect: SocketAddr,
    /// Source file.
    #[arg(long)]
    source: PathBuf,
    /// Total number of bidirectional streams across all connections.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u64).range(1..=64))]
    streams: u64,
    /// Number of independent QUIC connections.
    #[arg(long, default_value_t = 1, value_parser = clap::value_parser!(u64).range(1..=32))]
    connections: u64,
    /// Congestion control algorithm.
    #[arg(long, value_enum, default_value = "bbr")]
    cc: Cc,
    /// UDP socket buffer per connection, in MiB.
    #[arg(long, default_value_t = 32, value_parser = clap::value_parser!(u64).range(1..=512))]
    udp_buffer_mib: u64,
}

#[derive(Debug)]
struct ConnStats {
    index: u64,
    bytes: u64,
    streams: u64,
    handshake_ms: f64,
    cpu_ns: u128,
    rtt_ms: f64,
    min_rtt_ms: f64,
    cwnd: u64,
    lost_packets: u64,
    sent_packets: u64,
    udp_tx: u64,
    udp_rx: u64,
    started: Instant,
    finished: Instant,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Server(args) => run_server(args),
        Cmd::Client(args) => run_client(args),
    }
}

fn validate(total_streams: u64, connections: u64, base: SocketAddr) -> Result<()> {
    if connections == 0 {
        bail!("--connections must be at least 1");
    }
    if total_streams < connections {
        bail!("--streams ({total_streams}) must be >= --connections ({connections})");
    }
    base.port()
        .checked_add(connections as u16 - 1)
        .ok_or_else(|| anyhow!("port range overflows for {} connections", connections))?;
    Ok(())
}

/// Return (global first stream index, stream count) for one shard.
fn shard_streams(total: u64, connections: u64, index: u64) -> (u64, u64) {
    let base = total / connections;
    let rem = total % connections;
    let count = base + u64::from(index < rem);
    let start = index * base + index.min(rem);
    (start, count)
}

fn run_server(args: ServerArgs) -> Result<()> {
    validate(args.streams, args.connections, args.listen)?;
    let output = Arc::new(
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&args.output)
            .with_context(|| format!("open {}", args.output.display()))?,
    );
    let barrier = Arc::new(tokio::sync::Barrier::new(args.connections as usize));
    let cpu_start = cpu_ticks()?;
    let nframes = args.expect_bytes.div_ceil(FRAME_PAYLOAD as u64);
    let mut handles = Vec::new();
    for index in 0..args.connections {
        let (start, count) = shard_streams(args.streams, args.connections, index);
        let addr = SocketAddr::new(args.listen.ip(), args.listen.port() + index as u16);
        let output = Arc::clone(&output);
        let barrier = Arc::clone(&barrier);
        let cc = args.cc;
        let buffer = args.udp_buffer_mib;
        let expected = shard_bytes(args.expect_bytes, nframes, args.streams, start, count);
        handles.push(
            thread::Builder::new()
                .name(format!("m9-multi-srv-{index}"))
                .spawn(move || {
                    server_thread(index, addr, expected, output, count, cc, buffer, barrier)
                })
                .with_context(|| format!("spawn server thread {index}"))?,
        );
    }

    let mut stats = Vec::with_capacity(handles.len());
    for handle in handles {
        stats.push(
            handle
                .join()
                .map_err(|_| anyhow!("server thread panicked"))??,
        );
    }
    let total: u64 = stats.iter().map(|s| s.bytes).sum();
    if total != args.expect_bytes {
        bail!("received {total} bytes, expected {}", args.expect_bytes);
    }
    output
        .set_len(args.expect_bytes)
        .context("set output length")?;

    for stats in &stats {
        print_shard("server", stats);
    }
    print_aggregate(
        "server",
        &stats,
        args.streams,
        args.connections,
        args.cc,
        cpu_start,
    );
    Ok(())
}

/// Bytes assigned to one shard's streams for a known file size.
fn shard_bytes(size: u64, nframes: u64, total_streams: u64, first: u64, count: u64) -> u64 {
    let mut bytes = 0u64;
    for local in 0..count {
        let mut frame = first + local;
        while frame < nframes {
            let offset = frame * FRAME_PAYLOAD as u64;
            bytes += (size - offset).min(FRAME_PAYLOAD as u64);
            frame += total_streams;
        }
    }
    bytes
}

fn run_client(args: ClientArgs) -> Result<()> {
    validate(args.streams, args.connections, args.connect)?;
    let size = fs::metadata(&args.source)
        .with_context(|| format!("stat {}", args.source.display()))?
        .len();
    let file =
        File::open(&args.source).with_context(|| format!("open {}", args.source.display()))?;
    let file = Arc::new(file);
    let barrier = Arc::new(tokio::sync::Barrier::new(args.connections as usize));
    let cpu_start = cpu_ticks()?;
    let nframes = size.div_ceil(FRAME_PAYLOAD as u64);
    let mut handles = Vec::new();
    for index in 0..args.connections {
        let (start, count) = shard_streams(args.streams, args.connections, index);
        let addr = SocketAddr::new(args.connect.ip(), args.connect.port() + index as u16);
        let file = Arc::clone(&file);
        let barrier = Arc::clone(&barrier);
        let cc = args.cc;
        let buffer = args.udp_buffer_mib;
        let total_streams = args.streams;
        handles.push(
            thread::Builder::new()
                .name(format!("m9-multi-cli-{index}"))
                .spawn(move || {
                    client_thread(
                        index,
                        addr,
                        Arc::clone(&file),
                        size,
                        nframes,
                        start,
                        count,
                        total_streams,
                        cc,
                        buffer,
                        barrier,
                    )
                })
                .with_context(|| format!("spawn client thread {index}"))?,
        );
    }

    let mut stats = Vec::with_capacity(handles.len());
    for handle in handles {
        stats.push(
            handle
                .join()
                .map_err(|_| anyhow!("client thread panicked"))??,
        );
    }
    let total: u64 = stats.iter().map(|s| s.bytes).sum();
    if total != size {
        bail!("sent {total} bytes, expected {size}");
    }
    for stats in &stats {
        print_shard("client", stats);
    }
    print_aggregate(
        "client",
        &stats,
        args.streams,
        args.connections,
        args.cc,
        cpu_start,
    );
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn server_thread(
    index: u64,
    addr: SocketAddr,
    expected_bytes: u64,
    output: Arc<File>,
    stream_count: u64,
    cc: Cc,
    buffer_mib: u64,
    barrier: Arc<tokio::sync::Barrier>,
) -> Result<ConnStats> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build server runtime")?;
    runtime.block_on(server_shard(
        index,
        addr,
        expected_bytes,
        output,
        stream_count,
        cc,
        buffer_mib,
        barrier,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn server_shard(
    index: u64,
    addr: SocketAddr,
    expected_bytes: u64,
    output: Arc<File>,
    stream_count: u64,
    cc: Cc,
    buffer_mib: u64,
    barrier: Arc<tokio::sync::Barrier>,
) -> Result<ConnStats> {
    let socket = bind_udp(addr, buffer_mib)?;
    let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
    let endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(server_config(cc)?),
        socket,
        runtime,
    )
    .context("create QUIC server endpoint")?;

    let incoming = tokio::time::timeout(STREAM_ACCEPT_TIMEOUT, endpoint.accept())
        .await
        .context("timed out waiting for QUIC connection")?
        .ok_or_else(|| anyhow!("QUIC endpoint closed"))?;
    let conn = incoming
        .await
        .map_err(|err| anyhow!("QUIC handshake: {err}"))?;

    let mut receivers = Vec::with_capacity(stream_count as usize);
    for _ in 0..stream_count {
        let (_, recv) = tokio::time::timeout(STREAM_ACCEPT_TIMEOUT, conn.accept_bi())
            .await
            .context("timed out waiting for QUIC stream")?
            .map_err(|err| anyhow!("accept QUIC stream: {err}"))?;
        receivers.push(recv);
    }

    tokio::time::timeout(BARRIER_TIMEOUT, barrier.wait())
        .await
        .context("timed out waiting for peer connections")?;
    let started = Instant::now();
    let cpu_start = thread_cpu_ns()?;

    let mut tasks = tokio::task::JoinSet::new();
    for recv in receivers {
        let output = Arc::clone(&output);
        tasks.spawn(async move { read_stream(recv, output).await });
    }
    let mut received = 0u64;
    while let Some(result) = tasks.join_next().await {
        received += result.map_err(|err| anyhow!("stream task: {err}"))??;
    }
    if received != expected_bytes {
        bail!("connection {index} received {received} bytes, expected {expected_bytes}");
    }

    let finished = Instant::now();
    let cpu_ns = thread_cpu_ns()?.saturating_sub(cpu_start);
    let stats = conn.stats();

    let mut ok = conn
        .open_uni()
        .await
        .map_err(|err| anyhow!("open OK stream: {err}"))?;
    ok.write_all(b"OK")
        .await
        .map_err(|err| anyhow!("write OK: {err}"))?;
    ok.finish().map_err(|err| anyhow!("finish OK: {err}"))?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    conn.close(0u32.into(), b"bye");
    Ok(ConnStats {
        index,
        bytes: received,
        streams: stream_count,
        handshake_ms: 0.0,
        cpu_ns,
        rtt_ms: stats.path.rtt.as_secs_f64() * 1000.0,
        min_rtt_ms: stats.path.min_rtt.as_secs_f64() * 1000.0,
        cwnd: stats.path.cwnd,
        lost_packets: stats.path.lost_packets,
        sent_packets: stats.path.sent_packets,
        udp_tx: stats.udp_tx.datagrams,
        udp_rx: stats.udp_rx.datagrams,
        started,
        finished,
    })
}

#[allow(clippy::too_many_arguments)]
fn client_thread(
    index: u64,
    addr: SocketAddr,
    file: Arc<File>,
    size: u64,
    nframes: u64,
    start_stream: u64,
    stream_count: u64,
    total_streams: u64,
    cc: Cc,
    buffer_mib: u64,
    barrier: Arc<tokio::sync::Barrier>,
) -> Result<ConnStats> {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .context("build client runtime")?;
    runtime.block_on(client_shard(
        index,
        addr,
        file,
        size,
        nframes,
        start_stream,
        stream_count,
        total_streams,
        cc,
        buffer_mib,
        barrier,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn client_shard(
    index: u64,
    addr: SocketAddr,
    file: Arc<File>,
    size: u64,
    nframes: u64,
    start_stream: u64,
    stream_count: u64,
    total_streams: u64,
    cc: Cc,
    buffer_mib: u64,
    barrier: Arc<tokio::sync::Barrier>,
) -> Result<ConnStats> {
    let endpoint = client_endpoint(cc, buffer_mib)?;
    let connect_started = Instant::now();
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(addr, "qsync")?)
        .await
        .context("QUIC handshake timeout")?
        .map_err(|err| anyhow!("QUIC handshake: {err}"))?;
    let handshake_ms = connect_started.elapsed().as_secs_f64() * 1000.0;

    let mut senders = Vec::with_capacity(stream_count as usize);
    for _ in 0..stream_count {
        let (send, _recv) = conn
            .open_bi()
            .await
            .map_err(|err| anyhow!("open QUIC stream: {err}"))?;
        senders.push(send);
    }

    tokio::time::timeout(BARRIER_TIMEOUT, barrier.wait())
        .await
        .context("timed out waiting for peer connections")?;
    let started = Instant::now();
    let cpu_start = thread_cpu_ns()?;

    let mut tasks = tokio::task::JoinSet::new();
    for (local, mut send) in senders.into_iter().enumerate() {
        let file = Arc::clone(&file);
        let frame_start = start_stream + local as u64;
        tasks.spawn(async move {
            send_frames(file, size, frame_start, total_streams, nframes, &mut send).await
        });
    }
    let mut sent = 0u64;
    while let Some(result) = tasks.join_next().await {
        sent += result.map_err(|err| anyhow!("stream task: {err}"))??;
    }

    let mut ok = tokio::time::timeout(OK_TIMEOUT, conn.accept_uni())
        .await
        .context("timed out waiting for server OK")?
        .map_err(|err| anyhow!("accept OK stream: {err}"))?;
    let ok = ok
        .read_to_end(64)
        .await
        .map_err(|err| anyhow!("read OK: {err}"))?;
    if !ok.starts_with(b"OK") {
        bail!("unexpected server OK: {:?}", String::from_utf8_lossy(&ok));
    }

    let finished = Instant::now();
    let cpu_ns = thread_cpu_ns()?.saturating_sub(cpu_start);
    let stats = conn.stats();
    conn.close(0u32.into(), b"bye");
    Ok(ConnStats {
        index,
        bytes: sent,
        streams: stream_count,
        handshake_ms,
        cpu_ns,
        rtt_ms: stats.path.rtt.as_secs_f64() * 1000.0,
        min_rtt_ms: stats.path.min_rtt.as_secs_f64() * 1000.0,
        cwnd: stats.path.cwnd,
        lost_packets: stats.path.lost_packets,
        sent_packets: stats.path.sent_packets,
        udp_tx: stats.udp_tx.datagrams,
        udp_rx: stats.udp_rx.datagrams,
        started,
        finished,
    })
}

async fn read_stream(mut recv: quinn::RecvStream, output: Arc<File>) -> Result<u64> {
    let mut buf = vec![0u8; 1024 * 1024];
    let mut pending = Vec::with_capacity(FRAME_HEADER_LEN + FRAME_PAYLOAD);
    let mut received = 0u64;
    loop {
        let read = recv
            .read(&mut buf)
            .await
            .map_err(|err| anyhow!("read QUIC stream: {err}"))?;
        let Some(read) = read else {
            break;
        };
        if read == 0 {
            continue;
        }
        pending.extend_from_slice(&buf[..read]);
        received += parse_frames(&mut pending, &output)?;
    }
    if !pending.is_empty() {
        bail!("truncated frame at stream EOF ({} bytes)", pending.len());
    }
    Ok(received)
}

async fn send_frames(
    file: Arc<File>,
    size: u64,
    first_frame: u64,
    stride: u64,
    nframes: u64,
    send: &mut quinn::SendStream,
) -> Result<u64> {
    let mut pending = Vec::with_capacity(FRAME_HEADER_LEN + FRAME_PAYLOAD);
    let mut frame_index = first_frame;
    let mut sent = 0u64;
    while frame_index < nframes {
        load_frame(&file, size, frame_index, &mut pending)?;
        sent += (pending.len() - FRAME_HEADER_LEN) as u64;
        send.write_all(&pending)
            .await
            .map_err(|err| anyhow!("write QUIC stream: {err}"))?;
        frame_index += stride;
    }
    send.finish()
        .map_err(|err| anyhow!("finish QUIC stream: {err}"))?;
    Ok(sent)
}

fn load_frame(file: &File, size: u64, frame_index: u64, pending: &mut Vec<u8>) -> Result<()> {
    let offset = frame_index * FRAME_PAYLOAD as u64;
    let len = (size - offset).min(FRAME_PAYLOAD as u64) as usize;
    pending.resize(FRAME_HEADER_LEN + len, 0);
    file.read_exact_at(&mut pending[FRAME_HEADER_LEN..], offset)
        .with_context(|| format!("read source at {offset}"))?;
    let checksum = checksum::frame_checksum(&pending[FRAME_HEADER_LEN..]);
    let header = FrameHeader {
        frame_type: FrameType::ChunkData,
        chunk_id: frame_index,
        offset,
        length: len as u32,
        checksum,
    };
    header.encode_into(&mut pending[..FRAME_HEADER_LEN]);
    Ok(())
}

fn parse_frames(buf: &mut Vec<u8>, output: &File) -> Result<u64> {
    let mut received = 0u64;
    loop {
        if buf.len() < FRAME_HEADER_LEN {
            break;
        }
        let mut header_bytes = [0u8; FRAME_HEADER_LEN];
        header_bytes.copy_from_slice(&buf[..FRAME_HEADER_LEN]);
        let header =
            FrameHeader::decode(&header_bytes).map_err(|err| anyhow!("frame header: {err}"))?;
        if header.frame_type != FrameType::ChunkData {
            bail!("unexpected frame type");
        }
        let total = FRAME_HEADER_LEN + header.length as usize;
        if buf.len() < total {
            break;
        }
        let payload = &buf[FRAME_HEADER_LEN..total];
        if checksum::frame_checksum(payload) != header.checksum {
            bail!("checksum mismatch at chunk {}", header.chunk_id);
        }
        output
            .write_all_at(payload, header.offset)
            .with_context(|| format!("write output at {}", header.offset))?;
        received += payload.len() as u64;
        buf.drain(..total);
    }
    Ok(received)
}

fn print_shard(role: &str, stats: &ConnStats) {
    let wall = stats.finished.duration_since(stats.started);
    println!(
        "m9-multi: role={role} conn={} bytes={} wall_s={:.3} mib_s={:.2} \
         cpu_ms={:.1} handshake_ms={:.1} rtt_ms={:.3} min_rtt_ms={:.3} \
         cwnd={} lost_packets={} sent_packets={} udp_tx={} udp_rx={} streams={}",
        stats.index,
        stats.bytes,
        wall.as_secs_f64(),
        mib_per_sec(stats.bytes, wall),
        stats.cpu_ns as f64 / 1_000_000.0,
        stats.handshake_ms,
        stats.rtt_ms,
        stats.min_rtt_ms,
        stats.cwnd,
        stats.lost_packets,
        stats.sent_packets,
        stats.udp_tx,
        stats.udp_rx,
        stats.streams,
    );
}

fn print_aggregate(
    role: &str,
    stats: &[ConnStats],
    total_streams: u64,
    connections: u64,
    cc: Cc,
    cpu_start: (u64, u64),
) {
    let bytes: u64 = stats.iter().map(|s| s.bytes).sum();
    let started = stats.iter().map(|s| s.started).min();
    let finished = stats.iter().map(|s| s.finished).max();
    let wall = match (started, finished) {
        (Some(start), Some(finish)) => finish.duration_since(start),
        _ => Duration::ZERO,
    };
    let cpu = cpu_ticks().unwrap_or((0, 0));
    println!(
        "m9-multi: role={role} connections={connections} streams={total_streams} \
         bytes={bytes} wall_s={:.3} mib_s={:.2} process_utime_ticks={} \
         process_stime_ticks={} rss_kib={} cc={}",
        wall.as_secs_f64(),
        mib_per_sec(bytes, wall),
        cpu.0.saturating_sub(cpu_start.0),
        cpu.1.saturating_sub(cpu_start.1),
        peak_rss_kib(),
        cc.as_str(),
    );
}

fn mib_per_sec(bytes: u64, wall: Duration) -> f64 {
    if wall.is_zero() {
        return 0.0;
    }
    bytes as f64 / (1024.0 * 1024.0) / wall.as_secs_f64()
}

/// Process CPU time in clock ticks (utime, stime) from /proc/self/stat.
fn cpu_ticks() -> Result<(u64, u64)> {
    let stat = fs::read_to_string("/proc/self/stat").context("read /proc/self/stat")?;
    let rest = stat
        .rsplit_once(')')
        .map(|(_, rest)| rest)
        .ok_or_else(|| anyhow!("malformed /proc/self/stat"))?;
    let fields: Vec<&str> = rest.split_whitespace().collect();
    let utime = fields
        .get(11)
        .ok_or_else(|| anyhow!("no utime in /proc/self/stat"))?
        .parse()
        .context("parse utime")?;
    let stime = fields
        .get(12)
        .ok_or_else(|| anyhow!("no stime in /proc/self/stat"))?
        .parse()
        .context("parse stime")?;
    Ok((utime, stime))
}

/// CPU time of the calling thread in nanoseconds.
fn thread_cpu_ns() -> Result<u128> {
    let mut ts = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    let rc = unsafe { libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) };
    if rc != 0 {
        return Err(io::Error::last_os_error()).context("clock_gettime thread CPU");
    }
    Ok(ts.tv_sec as u128 * 1_000_000_000 + ts.tv_nsec as u128)
}

/// Peak resident set size in KiB from /proc/self/status.
fn peak_rss_kib() -> u64 {
    fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|text| {
            text.lines().find_map(|line| {
                let rest = line.strip_prefix("VmHWM:")?;
                rest.split_whitespace().next()?.parse().ok()
            })
        })
        .unwrap_or(0)
}

fn transport_config(cc: Cc) -> Result<Arc<quinn::TransportConfig>> {
    let mut transport = quinn::TransportConfig::default();
    match cc {
        Cc::Bbr => transport
            .congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default())),
        Cc::Cubic => transport
            .congestion_controller_factory(Arc::new(quinn::congestion::CubicConfig::default())),
    };
    transport.max_concurrent_bidi_streams(quinn::VarInt::from_u32(64));
    transport.max_concurrent_uni_streams(quinn::VarInt::from_u32(8));
    transport.receive_window(quinn::VarInt::from_u32(32 * 1024 * 1024));
    transport.stream_receive_window(quinn::VarInt::from_u32(8 * 1024 * 1024));
    transport.send_window(32 * 1024 * 1024);
    transport.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(Duration::from_secs(60))
            .map_err(|err| anyhow!("idle timeout: {err:?}"))?,
    ));
    Ok(Arc::new(transport))
}

fn bind_udp(addr: SocketAddr, buffer_mib: u64) -> Result<std::net::UdpSocket> {
    let socket = std::net::UdpSocket::bind(addr).with_context(|| format!("bind UDP {addr}"))?;
    let size = (buffer_mib * 1024 * 1024) as libc::c_int;
    let fd = socket.as_raw_fd();
    for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                &size as *const libc::c_int as *const libc::c_void,
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error()).context("setsockopt UDP buffer");
        }
    }
    Ok(socket)
}

fn server_config(cc: Cc) -> Result<quinn::ServerConfig> {
    let certified = rcgen::generate_simple_self_signed(vec!["qsync".into()])
        .map_err(|err| anyhow!("generate certificate: {err}"))?;
    let cert = CertificateDer::from(certified.cert.der().to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder_with_provider(ring_provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| anyhow!("server TLS versions: {err}"))?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|err| anyhow!("server TLS config: {err}"))?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic_crypto =
        QuicServerConfig::try_from(crypto).map_err(|err| anyhow!("QUIC server crypto: {err:?}"))?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    config.transport_config(transport_config(cc)?);
    Ok(config)
}

fn client_endpoint(cc: Cc, buffer_mib: u64) -> Result<quinn::Endpoint> {
    let bind: SocketAddr = "0.0.0.0:0".parse().context("client bind address")?;
    let socket = bind_udp(bind, buffer_mib)?;
    let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
    let mut endpoint =
        quinn::Endpoint::new(quinn::EndpointConfig::default(), None, socket, runtime)
            .context("create QUIC client endpoint")?;
    let provider = ring_provider();
    let mut crypto = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|err| anyhow!("client TLS versions: {err}"))?
        .dangerous()
        .with_custom_certificate_verifier(SkipServerVerification::new(provider))
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic_crypto =
        QuicClientConfig::try_from(crypto).map_err(|err| anyhow!("QUIC client crypto: {err:?}"))?;
    let mut config = quinn::ClientConfig::new(Arc::new(quic_crypto));
    config.transport_config(transport_config(cc)?);
    endpoint.set_default_client_config(config);
    Ok(endpoint)
}

/// D1-only verifier: skip certificate validation to isolate transport
/// performance. Production QUIC pins the BLAKE3 certificate fingerprint.
#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

#[derive(Debug)]
struct SkipServerVerification(Arc<rustls::crypto::CryptoProvider>);

impl SkipServerVerification {
    fn new(provider: Arc<rustls::crypto::CryptoProvider>) -> Arc<Self> {
        Arc::new(Self(provider))
    }
}

impl rustls::client::danger::ServerCertVerifier for SkipServerVerification {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::shard_streams;

    #[test]
    fn shard_streams_cover_all_streams() {
        for total in 1..=32 {
            for connections in 1..=total {
                let mut next = 0;
                for index in 0..connections {
                    let (start, count) = shard_streams(total, connections, index);
                    assert_eq!(start, next);
                    assert!(count >= 1);
                    next += count;
                }
                assert_eq!(next, total);
            }
        }
    }
}
