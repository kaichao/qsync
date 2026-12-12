//! M8 prototype: QUIC data-plane throughput comparison.
//!
//! Carries qsync's 56 B chunk frames over one QUIC connection with multiple
//! bidirectional streams. The client and server do the same frame checksum
//! work as the production TCP data plane so that transport and congestion
//! control differences are comparable. Experiment-only: no resume, no
//! checkpoint, no control plane.
//!
//! Build with `--features m8`; the feature keeps quiche and BoringSSL out of
//! default and release builds.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use clap::{Parser, Subcommand, ValueEnum};
use qsync_core::checksum;
use qsync_core::protocol::frame::{FRAME_HEADER_LEN, FrameHeader, FrameType, MAX_FRAME_PAYLOAD};

const MAX_DATAGRAM_SIZE: usize = 1350;
const ALPN: &[u8] = b"qsync-m8";
/// Server-initiated unidirectional stream used for the final OK.
const CONTROL_STREAM_ID: u64 = 3;
const FRAME_PAYLOAD: usize = MAX_FRAME_PAYLOAD;
const MAX_WAIT: Duration = Duration::from_millis(10);
const MAX_BATCH: usize = 64;
const RECV_SCRATCH: usize = 1024 * 1024;

#[derive(Debug, Parser)]
#[command(name = "m8-quic", about = "qsync M8 QUIC throughput prototype")]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Receive frames over QUIC and write them at their frame offsets.
    Server(ServerArgs),
    /// Send a file over QUIC as 56 B frames on N streams.
    Client(ClientArgs),
}

#[derive(Debug, Clone, Copy, ValueEnum)]
enum Cc {
    Bbr,
    Cubic,
    Reno,
}

impl Cc {
    fn as_str(self) -> &'static str {
        match self {
            Cc::Bbr => "bbr",
            Cc::Cubic => "cubic",
            Cc::Reno => "reno",
        }
    }
}

#[derive(Debug, clap::Args)]
struct ServerArgs {
    /// UDP listen address.
    #[arg(long, default_value = "0.0.0.0:4433")]
    listen: SocketAddr,
    /// TLS certificate chain in PEM format.
    #[arg(long)]
    cert: PathBuf,
    /// TLS private key in PEM format.
    #[arg(long)]
    key: PathBuf,
    /// Expected payload bytes; OK is sent after receiving them.
    #[arg(long)]
    expect_bytes: u64,
    /// Output file; payloads are written at their frame offsets.
    #[arg(long)]
    output: PathBuf,
    /// Congestion control algorithm.
    #[arg(long, value_enum, default_value = "bbr")]
    cc: Cc,
    /// Diagnostic: override the BBR2 startup loss count that ends startup.
    #[arg(long)]
    bbr_startup_loss_count: Option<usize>,
}

#[derive(Debug, clap::Args)]
struct ClientArgs {
    /// Server address.
    #[arg(long)]
    connect: String,
    /// Source file.
    #[arg(long)]
    source: PathBuf,
    /// Number of bidirectional streams.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u64).range(1..=32))]
    streams: u64,
    /// Congestion control algorithm.
    #[arg(long, value_enum, default_value = "bbr")]
    cc: Cc,
    /// Diagnostic: override the BBR2 startup loss count that ends startup.
    #[arg(long)]
    bbr_startup_loss_count: Option<usize>,
}

fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Server(args) => server(args),
        Cmd::Client(args) => client(args),
    }
}

fn new_config(cc: Cc, bbr_startup_loss_count: Option<usize>) -> Result<quiche::Config> {
    let mut config = quiche::Config::new(quiche::PROTOCOL_VERSION)
        .map_err(|err| anyhow!("quiche config: {err:?}"))?;
    config
        .set_application_protos(&[ALPN])
        .map_err(|err| anyhow!("set ALPN: {err:?}"))?;
    config.set_max_idle_timeout(60_000);
    // The default 22,000-packet recovery limit is below the 1 Gbps / 100 ms
    // BDP once BBR grows the window; raise it so long WAN transfers are not
    // closed with PROTOCOL_VIOLATION.
    config.set_max_outstanding_sent_packets(std::num::NonZeroUsize::new(1_000_000));
    config.set_max_recv_udp_payload_size(MAX_DATAGRAM_SIZE);
    config.set_max_send_udp_payload_size(MAX_DATAGRAM_SIZE);
    config.set_initial_max_data(256 * 1024 * 1024);
    config.set_initial_max_stream_data_bidi_local(64 * 1024 * 1024);
    config.set_initial_max_stream_data_bidi_remote(64 * 1024 * 1024);
    config.set_initial_max_stream_data_uni(1024 * 1024);
    config.set_initial_max_streams_bidi(32);
    config.set_initial_max_streams_uni(8);
    config.set_disable_active_migration(true);
    config
        .set_cc_algorithm_name(cc.as_str())
        .map_err(|err| anyhow!("set cc {}: {err:?}", cc.as_str()))?;
    if let Some(count) = bbr_startup_loss_count {
        config.set_custom_bbr_params(quiche::BbrParams {
            startup_full_loss_count: Some(count),
            ..Default::default()
        });
    }
    Ok(config)
}

fn client(args: ClientArgs) -> Result<()> {
    let started = Instant::now();
    let cpu_start = cpu_ticks()?;

    let size = fs::metadata(&args.source)
        .with_context(|| format!("stat {}", args.source.display()))?
        .len();
    let file =
        File::open(&args.source).with_context(|| format!("open {}", args.source.display()))?;

    let peer = args
        .connect
        .to_socket_addrs()
        .with_context(|| format!("resolve {}", args.connect))?
        .next()
        .ok_or_else(|| anyhow!("no address for {}", args.connect))?;
    let bind = if peer.is_ipv4() {
        "0.0.0.0:0"
    } else {
        "[::]:0"
    };
    let socket = UdpSocket::bind(bind).context("bind UDP socket")?;
    tune_socket(&socket)?;
    socket.set_nonblocking(true)?;
    let local = socket.local_addr()?;

    let mut config = new_config(args.cc, args.bbr_startup_loss_count)?;
    config.verify_peer(false);

    let mut scid_bytes = [0u8; 16];
    File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut scid_bytes))
        .context("read /dev/urandom")?;
    let scid = quiche::ConnectionId::from_ref(&scid_bytes);
    let mut conn = quiche::connect(Some("qsync-m8"), &scid, local, peer, &mut config)
        .map_err(|err| anyhow!("quiche connect: {err:?}"))?;

    let nframes = size.div_ceil(FRAME_PAYLOAD as u64);
    let nstreams = args.streams;
    let mut streams: Vec<SendStream> = (0..nstreams)
        .map(|index| SendStream {
            sid: index * 4,
            next_frame: index,
            pending: Vec::new(),
            pending_off: 0,
            fin_sent: false,
        })
        .collect();

    let mut buf = [0u8; 65535];
    let mut out = [0u8; MAX_DATAGRAM_SIZE];
    let mut control: Vec<u8> = Vec::new();
    let mut queued_bytes = 0u64;
    let mut done = false;
    let mut last_progress = Instant::now();

    let mut poll_fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };

    while !done {
        if conn.timeout().map(|wait| wait.is_zero()).unwrap_or(false) {
            conn.on_timeout();
        }
        let wait_ms = conn
            .timeout()
            .map(|wait| wait.as_millis().min(MAX_WAIT.as_millis()) as libc::c_int)
            .unwrap_or(MAX_WAIT.as_millis() as libc::c_int);
        let ready = unsafe { libc::poll(&mut poll_fd, 1, wait_ms) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err).context("poll");
            }
        } else if ready == 0 {
            conn.on_timeout();
        }

        // Batch datagrams before sending so one ACK frame covers several
        // packets and the stream/cwnd path runs once per batch.
        let mut drained = 0;
        loop {
            if drained == MAX_BATCH {
                break;
            }
            match socket.recv_from(&mut buf) {
                Ok((len, from)) => {
                    drained += 1;
                    let info = quiche::RecvInfo { from, to: local };
                    // Invalid packets are dropped; recoverable errors
                    // surface as timeouts instead.
                    let _ = conn.recv(&mut buf[..len], info);
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err).context("recv"),
            }
        }

        for sid in conn.readable() {
            if sid == CONTROL_STREAM_ID {
                let mut control_buf = [0u8; 64];
                while let Ok((read, fin)) = conn.stream_recv(CONTROL_STREAM_ID, &mut control_buf) {
                    control.extend_from_slice(&control_buf[..read]);
                    if fin {
                        done = control.starts_with(b"OK");
                    }
                }
            }
        }

        if !done && conn.is_established() {
            for stream in streams.iter_mut() {
                if stream.fin_sent {
                    continue;
                }
                loop {
                    if stream.pending_off == stream.pending.len() {
                        if stream.next_frame >= nframes {
                            match conn.stream_send(stream.sid, &[], true) {
                                Ok(_) => stream.fin_sent = true,
                                Err(quiche::Error::Done) => {}
                                Err(err) => {
                                    return Err(anyhow!("fin stream {}: {err:?}", stream.sid));
                                }
                            }
                            break;
                        }
                        let len = load_frame(&file, size, stream.next_frame, &mut stream.pending)?;
                        queued_bytes += len as u64;
                        stream.pending_off = 0;
                        stream.next_frame += nstreams;
                    }
                    match conn.stream_send(stream.sid, &stream.pending[stream.pending_off..], false)
                    {
                        Ok(0) => break,
                        Ok(sent) => {
                            stream.pending_off += sent;
                            if stream.pending_off == stream.pending.len() {
                                continue;
                            }
                            break;
                        }
                        Err(quiche::Error::Done) => break,
                        Err(err) => {
                            return Err(anyhow!("send stream {}: {err:?}", stream.sid));
                        }
                    }
                }
            }
        }

        flush(&mut conn, &socket, &mut out)?;

        if last_progress.elapsed() >= Duration::from_secs(5) {
            eprintln!("progress: queued={queued_bytes}/{size} bytes");
            last_progress = Instant::now();
        }
        if conn.is_closed() {
            for (side, error) in [("local", conn.local_error()), ("peer", conn.peer_error())] {
                if let Some(error) = error {
                    eprintln!(
                        "{side} connection error: code={} app={} reason={}",
                        error.error_code,
                        error.is_app,
                        String::from_utf8_lossy(&error.reason)
                    );
                }
            }
            bail!("connection closed before completion");
        }
    }

    let wall = started.elapsed();
    let cpu = cpu_ticks()?;
    let stats = conn.stats();
    println!(
        "m8-quic: role=client bytes={size} wall_s={:.3} mib_s={:.2} \
         utime_ticks={} stime_ticks={} sent={} recv={} lost={} retrans={} \
         sent_bytes={} recv_bytes={} cc={} streams={nstreams}",
        wall.as_secs_f64(),
        mib_per_sec(size, wall),
        cpu.0.saturating_sub(cpu_start.0),
        cpu.1.saturating_sub(cpu_start.1),
        stats.sent,
        stats.recv,
        stats.lost,
        stats.retrans,
        stats.sent_bytes,
        stats.recv_bytes,
        args.cc.as_str(),
    );

    let _ = conn.close(false, 0, b"bye");
    flush(&mut conn, &socket, &mut out)?;
    Ok(())
}

fn server(args: ServerArgs) -> Result<()> {
    let cpu_start = cpu_ticks()?;
    let mut config = new_config(args.cc, args.bbr_startup_loss_count)?;
    config
        .load_cert_chain_from_pem_file(
            args.cert
                .to_str()
                .ok_or_else(|| anyhow!("cert path is not UTF-8"))?,
        )
        .map_err(|err| anyhow!("load cert: {err:?}"))?;
    config
        .load_priv_key_from_pem_file(
            args.key
                .to_str()
                .ok_or_else(|| anyhow!("key path is not UTF-8"))?,
        )
        .map_err(|err| anyhow!("load key: {err:?}"))?;

    let socket = UdpSocket::bind(args.listen).with_context(|| format!("bind {}", args.listen))?;
    tune_socket(&socket)?;
    socket.set_nonblocking(true)?;
    let local = socket.local_addr()?;
    let mut output = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .open(&args.output)
        .with_context(|| format!("open {}", args.output.display()))?;

    let mut buf = [0u8; 65535];
    let mut out = [0u8; MAX_DATAGRAM_SIZE];
    let mut scratch = vec![0u8; RECV_SCRATCH];
    let mut conn: Option<quiche::Connection> = None;
    let mut streams: HashMap<u64, StreamState> = HashMap::new();
    let mut received = 0u64;
    let mut ok_sent = false;
    let mut started: Option<Instant> = None;
    let mut finished: Option<Instant> = None;

    let mut poll_fd = libc::pollfd {
        fd: socket.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };

    loop {
        if let Some(current) = conn.as_mut() {
            if current
                .timeout()
                .map(|wait| wait.is_zero())
                .unwrap_or(false)
            {
                current.on_timeout();
            }
        }
        let wait_ms = conn
            .as_ref()
            .and_then(|current| current.timeout())
            .map(|wait| wait.as_millis().min(MAX_WAIT.as_millis()) as libc::c_int)
            .unwrap_or(MAX_WAIT.as_millis() as libc::c_int);
        let ready = unsafe { libc::poll(&mut poll_fd, 1, wait_ms) };
        if ready < 0 {
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err).context("poll");
            }
        } else if ready == 0 {
            if let Some(current) = conn.as_mut() {
                current.on_timeout();
            }
        }

        // Batch datagrams before sending so one ACK frame covers several
        // packets and the stream/cwnd path runs once per batch.
        let mut drained = 0;
        loop {
            if drained == MAX_BATCH {
                break;
            }
            match socket.recv_from(&mut buf) {
                Ok((len, from)) => {
                    drained += 1;
                    if conn.is_none() {
                        let dcid = match quiche::Header::from_slice(
                            &mut buf[..len],
                            quiche::MAX_CONN_ID_LEN,
                        ) {
                            Ok(header) if header.ty == quiche::Type::Initial => {
                                Some(header.dcid.as_ref().to_vec())
                            }
                            _ => None,
                        };
                        let Some(dcid) = dcid else {
                            continue;
                        };
                        let scid = quiche::ConnectionId::from_vec(dcid);
                        conn = Some(
                            quiche::accept(&scid, None, local, from, &mut config)
                                .map_err(|err| anyhow!("quiche accept: {err:?}"))?,
                        );
                        started = Some(Instant::now());
                    }
                    let current = conn.as_mut().expect("connection was just created");
                    let _ = current.recv(&mut buf[..len], quiche::RecvInfo { from, to: local });
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => break,
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(err) => return Err(err).context("recv"),
            }
        }

        let Some(current) = conn.as_mut() else {
            continue;
        };

        for sid in current.readable() {
            let state = streams.entry(sid).or_default();
            loop {
                match current.stream_recv(sid, &mut scratch) {
                    Ok((0, fin)) => {
                        if fin {
                            state.eof = true;
                        }
                        break;
                    }
                    Ok((read, fin)) => {
                        state.buf.extend_from_slice(&scratch[..read]);
                        if fin {
                            state.eof = true;
                        }
                    }
                    Err(quiche::Error::Done) => break,
                    Err(quiche::Error::InvalidStreamState(_)) => break,
                    Err(err) => return Err(anyhow!("recv stream {sid}: {err:?}")),
                }
            }
            received += parse_frames(sid, state, &mut output)?;
        }

        if received > args.expect_bytes {
            bail!(
                "received {received} bytes, expected only {}",
                args.expect_bytes
            );
        }
        if !ok_sent && received == args.expect_bytes {
            match current.stream_send(CONTROL_STREAM_ID, b"OK", true) {
                Ok(_) => {
                    ok_sent = true;
                    finished = Some(Instant::now());
                }
                Err(quiche::Error::Done) => {}
                Err(err) => return Err(anyhow!("send OK: {err:?}")),
            }
        }

        flush(current, &socket, &mut out)?;

        if current.is_closed() {
            break;
        }
        if let Some(end) = finished {
            if end.elapsed() > Duration::from_secs(10) {
                break;
            }
        }
    }

    let end = finished.unwrap_or_else(Instant::now);
    let wall = started
        .map(|start| end.duration_since(start))
        .unwrap_or_default();
    let cpu = cpu_ticks()?;
    let stats = conn.as_ref().map(|current| current.stats());
    println!(
        "m8-quic: role=server bytes={received} wall_s={:.3} mib_s={:.2} \
         utime_ticks={} stime_ticks={} sent={} recv={} lost={} retrans={} \
         sent_bytes={} recv_bytes={} cc={}",
        wall.as_secs_f64(),
        mib_per_sec(received, wall),
        cpu.0.saturating_sub(cpu_start.0),
        cpu.1.saturating_sub(cpu_start.1),
        stats.as_ref().map(|value| value.sent).unwrap_or(0),
        stats.as_ref().map(|value| value.recv).unwrap_or(0),
        stats.as_ref().map(|value| value.lost).unwrap_or(0),
        stats.as_ref().map(|value| value.retrans).unwrap_or(0),
        stats.as_ref().map(|value| value.sent_bytes).unwrap_or(0),
        stats.as_ref().map(|value| value.recv_bytes).unwrap_or(0),
        args.cc.as_str(),
    );

    if let Some(mut current) = conn {
        let _ = current.close(false, 0, b"bye");
        flush(&mut current, &socket, &mut out)?;
    }
    Ok(())
}

struct SendStream {
    sid: u64,
    next_frame: u64,
    pending: Vec<u8>,
    pending_off: usize,
    fin_sent: bool,
}

#[derive(Default)]
struct StreamState {
    buf: Vec<u8>,
    #[allow(dead_code)]
    eof: bool,
}

fn load_frame(file: &File, size: u64, frame_index: u64, pending: &mut Vec<u8>) -> Result<usize> {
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
    Ok(len)
}

fn parse_frames(sid: u64, state: &mut StreamState, output: &mut File) -> Result<u64> {
    let mut received = 0u64;
    loop {
        if state.buf.len() < FRAME_HEADER_LEN {
            break;
        }
        let mut header_bytes = [0u8; FRAME_HEADER_LEN];
        header_bytes.copy_from_slice(&state.buf[..FRAME_HEADER_LEN]);
        let header = FrameHeader::decode(&header_bytes)
            .map_err(|err| anyhow!("frame header on stream {sid}: {err}"))?;
        if header.frame_type != FrameType::ChunkData {
            bail!("unexpected frame type on stream {sid}");
        }
        let total = FRAME_HEADER_LEN + header.length as usize;
        if state.buf.len() < total {
            break;
        }
        let payload = &state.buf[FRAME_HEADER_LEN..total];
        if checksum::frame_checksum(payload) != header.checksum {
            bail!(
                "checksum mismatch on stream {sid} chunk {}",
                header.chunk_id
            );
        }
        output
            .write_all_at(payload, header.offset)
            .with_context(|| format!("write output at {}", header.offset))?;
        received += payload.len() as u64;
        state.buf.drain(..total);
    }
    Ok(received)
}

/// Raise the UDP socket buffers so the BDP is not limited by the default
/// SO_RCVBUF/SO_SNDBUF. The kernel caps the value at net.core.rmem_max /
/// wmem_max, which the experiment runner raises on both hosts.
fn tune_socket(socket: &UdpSocket) -> Result<()> {
    let size: libc::c_int = 32 * 1024 * 1024;
    let fd = socket.as_raw_fd();
    for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        let rc = unsafe {
            libc::setsockopt(
                fd,
                libc::SOL_SOCKET,
                option,
                &size as *const libc::c_int as *const libc::c_void,
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            return Err(io::Error::last_os_error()).context("setsockopt UDP buffer");
        }
    }
    Ok(())
}

fn flush(conn: &mut quiche::Connection, socket: &UdpSocket, out: &mut [u8]) -> Result<()> {
    loop {
        match conn.send(out) {
            Ok((write, info)) => {
                if write == 0 {
                    break;
                }
                let mut attempts = 0;
                loop {
                    match socket.send_to(&out[..write], info.to) {
                        Ok(_) => break,
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock && attempts < 1000 => {
                            attempts += 1;
                            std::thread::sleep(Duration::from_micros(100));
                        }
                        Err(err) => return Err(err).context("sendto"),
                    }
                }
            }
            Err(quiche::Error::Done) => break,
            Err(err) => return Err(anyhow!("conn send: {err:?}")),
        }
    }
    Ok(())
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
