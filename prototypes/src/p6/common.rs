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

pub const ALPN: &[u8] = b"qsync/1";
pub const FRAME_PAYLOAD: usize = MAX_FRAME_PAYLOAD;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
pub const STREAM_ACCEPT_TIMEOUT: Duration = Duration::from_secs(60);
pub const OK_TIMEOUT: Duration = Duration::from_secs(300);
pub const BARRIER_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Parser)]
#[command(
    name = "w2-p6",
    about = "qsync W2/P6 controlled QUIC library A/B prototype"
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
pub enum Cc {
    Bbr,
    Cubic,
}

impl Cc {
    pub fn as_str(self) -> &'static str {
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
    /// Server certificate in DER format.
    #[arg(long)]
    cert: PathBuf,
    /// Server PKCS#8 private key in DER format.
    #[arg(long)]
    key: PathBuf,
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
    /// Trusted server certificate in DER format.
    #[arg(long)]
    cert: PathBuf,
}

#[derive(Debug)]
pub struct ConnStats {
    pub index: u64,
    pub bytes: u64,
    pub streams: u64,
    pub handshake_ms: f64,
    pub cpu_ns: u128,
    pub rtt_ms: f64,
    pub min_rtt_ms: f64,
    pub cwnd: u64,
    pub lost_packets: u64,
    pub sent_packets: u64,
    pub udp_tx: u64,
    pub udp_rx: u64,
    pub started: Instant,
    pub finished: Instant,
}

pub trait Backend {
    const NAME: &'static str;

    #[allow(clippy::too_many_arguments)]
    fn server_thread(
        index: u64,
        addr: SocketAddr,
        expected_bytes: u64,
        output: Arc<File>,
        stream_count: u64,
        cc: Cc,
        buffer_mib: u64,
        cert_der: Arc<Vec<u8>>,
        key_der: Arc<Vec<u8>>,
        barrier: Arc<tokio::sync::Barrier>,
    ) -> Result<ConnStats>;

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
        cert_der: Arc<Vec<u8>>,
        barrier: Arc<tokio::sync::Barrier>,
    ) -> Result<ConnStats>;
}

pub fn run<B: Backend>() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Server(args) => run_server::<B>(args),
        Cmd::Client(args) => run_client::<B>(args),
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
pub fn shard_streams(total: u64, connections: u64, index: u64) -> (u64, u64) {
    let base = total / connections;
    let rem = total % connections;
    let count = base + u64::from(index < rem);
    let start = index * base + index.min(rem);
    (start, count)
}

fn run_server<B: Backend>(args: ServerArgs) -> Result<()> {
    validate(args.streams, args.connections, args.listen)?;
    let output = Arc::new(
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&args.output)
            .with_context(|| format!("open {}", args.output.display()))?,
    );
    let cert_der = Arc::new(
        fs::read(&args.cert)
            .with_context(|| format!("read certificate {}", args.cert.display()))?,
    );
    let key_der = Arc::new(
        fs::read(&args.key).with_context(|| format!("read private key {}", args.key.display()))?,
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
        let cert_der = Arc::clone(&cert_der);
        let key_der = Arc::clone(&key_der);
        let cc = args.cc;
        let buffer = args.udp_buffer_mib;
        let expected = shard_bytes(args.expect_bytes, nframes, args.streams, start, count);
        handles.push(
            thread::Builder::new()
                .name(format!("p6-srv-{index}"))
                .spawn(move || {
                    B::server_thread(
                        index, addr, expected, output, count, cc, buffer, cert_der, key_der,
                        barrier,
                    )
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
        print_shard::<B>("server", stats);
    }
    print_aggregate::<B>(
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

fn run_client<B: Backend>(args: ClientArgs) -> Result<()> {
    validate(args.streams, args.connections, args.connect)?;
    let size = fs::metadata(&args.source)
        .with_context(|| format!("stat {}", args.source.display()))?
        .len();
    let file =
        File::open(&args.source).with_context(|| format!("open {}", args.source.display()))?;
    let file = Arc::new(file);
    let cert_der = Arc::new(
        fs::read(&args.cert)
            .with_context(|| format!("read certificate {}", args.cert.display()))?,
    );
    let barrier = Arc::new(tokio::sync::Barrier::new(args.connections as usize));
    let cpu_start = cpu_ticks()?;
    let nframes = size.div_ceil(FRAME_PAYLOAD as u64);
    let mut handles = Vec::new();
    for index in 0..args.connections {
        let (start, count) = shard_streams(args.streams, args.connections, index);
        let addr = SocketAddr::new(args.connect.ip(), args.connect.port() + index as u16);
        let file = Arc::clone(&file);
        let cert_der = Arc::clone(&cert_der);
        let barrier = Arc::clone(&barrier);
        let cc = args.cc;
        let buffer = args.udp_buffer_mib;
        let total_streams = args.streams;
        handles.push(
            thread::Builder::new()
                .name(format!("p6-cli-{index}"))
                .spawn(move || {
                    B::client_thread(
                        index,
                        addr,
                        file,
                        size,
                        nframes,
                        start,
                        count,
                        total_streams,
                        cc,
                        buffer,
                        cert_der,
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
        print_shard::<B>("client", stats);
    }
    print_aggregate::<B>(
        "client",
        &stats,
        args.streams,
        args.connections,
        args.cc,
        cpu_start,
    );
    Ok(())
}

fn print_shard<B: Backend>(role: &str, stats: &ConnStats) {
    let wall = stats.finished.duration_since(stats.started);
    println!(
        "w2-p6: role={role} variant={} conn={} bytes={} wall_s={:.3} mib_s={:.2} \
         cpu_ms={:.1} handshake_ms={:.1} rtt_ms={:.3} min_rtt_ms={:.3} \
         cwnd={} lost_packets={} sent_packets={} udp_tx={} udp_rx={} streams={}",
        B::NAME,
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

fn print_aggregate<B: Backend>(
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
        "w2-p6: role={role} variant={} connections={connections} streams={total_streams} \
         bytes={bytes} wall_s={:.3} mib_s={:.2} process_utime_ticks={} \
         process_stime_ticks={} rss_kib={} cc={}",
        B::NAME,
        wall.as_secs_f64(),
        mib_per_sec(bytes, wall),
        cpu.0.saturating_sub(cpu_start.0),
        cpu.1.saturating_sub(cpu_start.1),
        peak_rss_kib(),
        cc.as_str(),
    );
}

pub fn mib_per_sec(bytes: u64, wall: Duration) -> f64 {
    if wall.is_zero() {
        return 0.0;
    }
    bytes as f64 / (1024.0 * 1024.0) / wall.as_secs_f64()
}

/// Process CPU time in clock ticks (utime, stime) from /proc/self/stat.
pub fn cpu_ticks() -> Result<(u64, u64)> {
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
pub fn thread_cpu_ns() -> Result<u128> {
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
pub fn peak_rss_kib() -> u64 {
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

#[allow(dead_code)]
pub fn bind_udp(addr: SocketAddr, buffer_mib: u64) -> Result<std::net::UdpSocket> {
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

pub fn load_frame(file: &File, size: u64, frame_index: u64, pending: &mut Vec<u8>) -> Result<()> {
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

pub fn parse_frames(buf: &mut Vec<u8>, output: &File) -> Result<u64> {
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
