//! M9 Q0 prototype: quinn BBR stack validation.
//!
//! Carries qsync's 56 B chunk frames over one QUIC connection with N
//! bidirectional streams, assigned round-robin by 1 MiB frame as in M8.
//! Experiment-only: no resume, checkpoint, or SSH control plane. The Q0 gate
//! only validates that quinn/ring builds static musl, runs on the old kernel,
//! and can beat TCP+CUBIC under WAN emulation.
//!
//! Build with `--features m9`; the feature keeps quinn out of default and
//! release builds.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::mem::size_of;
use std::net::{SocketAddr, ToSocketAddrs};
use std::os::fd::AsRawFd;
use std::os::unix::fs::FileExt;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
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
const UDP_BUFFER: libc::c_int = 32 * 1024 * 1024;

#[derive(Debug, Parser)]
#[command(
    name = "m9-quic",
    about = "qsync M9 Q0 quinn stack validation prototype"
)]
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
    /// UDP listen address.
    #[arg(long, default_value = "0.0.0.0:4433")]
    listen: SocketAddr,
    /// Expected payload bytes; OK is sent after receiving them.
    #[arg(long)]
    expect_bytes: u64,
    /// Output file; payloads are written at their frame offsets.
    #[arg(long)]
    output: PathBuf,
    /// Number of bidirectional streams to accept.
    #[arg(long, default_value_t = 8, value_parser = clap::value_parser!(u64).range(1..=32))]
    streams: u64,
    /// Congestion control algorithm.
    #[arg(long, value_enum, default_value = "bbr")]
    cc: Cc,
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
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    match Cli::parse().cmd {
        Cmd::Server(args) => server(args).await,
        Cmd::Client(args) => client(args).await,
    }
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

fn bind_udp(addr: SocketAddr) -> Result<std::net::UdpSocket> {
    let socket = std::net::UdpSocket::bind(addr).with_context(|| format!("bind UDP {addr}"))?;
    let size = UDP_BUFFER;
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

fn client_endpoint(cc: Cc) -> Result<quinn::Endpoint> {
    let bind: SocketAddr = "0.0.0.0:0".parse().context("client bind address")?;
    let socket = bind_udp(bind)?;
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

async fn server(args: ServerArgs) -> Result<()> {
    let cpu_start = cpu_ticks()?;
    let socket = bind_udp(args.listen)?;
    let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
    let endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(server_config(args.cc)?),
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
    let started = Instant::now();

    let output = Arc::new(
        OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&args.output)
            .with_context(|| format!("open {}", args.output.display()))?,
    );
    let received = Arc::new(AtomicU64::new(0));
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..args.streams {
        let (_, mut recv) = tokio::time::timeout(STREAM_ACCEPT_TIMEOUT, conn.accept_bi())
            .await
            .context("timed out waiting for QUIC stream")?
            .map_err(|err| anyhow!("accept QUIC stream: {err}"))?;
        let output = output.clone();
        let received = received.clone();
        tasks.spawn(async move {
            let mut buf = vec![0u8; 1024 * 1024];
            let mut pending = Vec::with_capacity(FRAME_HEADER_LEN + FRAME_PAYLOAD);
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
                let bytes = parse_frames(&mut pending, &output)?;
                received.fetch_add(bytes, Ordering::Relaxed);
            }
            if !pending.is_empty() {
                bail!("truncated frame at stream EOF ({} bytes)", pending.len());
            }
            Ok::<(), anyhow::Error>(())
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.map_err(|err| anyhow!("stream task: {err}"))??;
    }
    let total = received.load(Ordering::Relaxed);
    if total != args.expect_bytes {
        bail!("received {total} bytes, expected {}", args.expect_bytes);
    }

    let mut send = conn
        .open_uni()
        .await
        .map_err(|err| anyhow!("open OK stream: {err}"))?;
    send.write_all(b"OK")
        .await
        .map_err(|err| anyhow!("write OK: {err}"))?;
    send.finish().map_err(|err| anyhow!("finish OK: {err}"))?;
    tokio::time::sleep(Duration::from_secs(2)).await;

    let wall = started.elapsed();
    let cpu = cpu_ticks()?;
    let stats = conn.stats();
    println!(
        "m9-quic: role=server bytes={total} wall_s={:.3} mib_s={:.2} \
         utime_ticks={} stime_ticks={} rss_kib={} rtt_ms={:.3} min_rtt_ms={:.3} \
         cwnd={} lost_packets={} sent_packets={} udp_tx={} udp_rx={} \
         cc={} streams={}",
        wall.as_secs_f64(),
        mib_per_sec(total, wall),
        cpu.0.saturating_sub(cpu_start.0),
        cpu.1.saturating_sub(cpu_start.1),
        peak_rss_kib(),
        stats.path.rtt.as_secs_f64() * 1000.0,
        stats.path.min_rtt.as_secs_f64() * 1000.0,
        stats.path.cwnd,
        stats.path.lost_packets,
        stats.path.sent_packets,
        stats.udp_tx.datagrams,
        stats.udp_rx.datagrams,
        args.cc.as_str(),
        args.streams,
    );
    conn.close(0u32.into(), b"bye");
    Ok(())
}

async fn client(args: ClientArgs) -> Result<()> {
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

    let endpoint = client_endpoint(args.cc)?;
    let connect_started = Instant::now();
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(peer, "qsync")?)
        .await
        .context("QUIC handshake timeout")?
        .map_err(|err| anyhow!("QUIC handshake: {err}"))?;
    let handshake = connect_started.elapsed();
    let started = Instant::now();

    let nframes = size.div_ceil(FRAME_PAYLOAD as u64);
    let nstreams = args.streams;
    let mut tasks = tokio::task::JoinSet::new();
    for index in 0..nstreams {
        let conn = conn.clone();
        let file = file.try_clone().context("clone source file")?;
        tasks.spawn(async move {
            let (mut send, _) = conn
                .open_bi()
                .await
                .map_err(|err| anyhow!("open QUIC stream: {err}"))?;
            let mut frame_index = index;
            let mut pending = Vec::with_capacity(FRAME_HEADER_LEN + FRAME_PAYLOAD);
            while frame_index < nframes {
                load_frame(&file, size, frame_index, &mut pending)?;
                send.write_all(&pending)
                    .await
                    .map_err(|err| anyhow!("write QUIC stream: {err}"))?;
                frame_index += nstreams;
            }
            send.finish()
                .map_err(|err| anyhow!("finish QUIC stream: {err}"))?;
            Ok::<(), anyhow::Error>(())
        });
    }
    while let Some(result) = tasks.join_next().await {
        result.map_err(|err| anyhow!("stream task: {err}"))??;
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

    let wall = started.elapsed();
    let cpu = cpu_ticks()?;
    let stats = conn.stats();
    println!(
        "m9-quic: role=client bytes={size} wall_s={:.3} mib_s={:.2} \
         handshake_ms={:.1} utime_ticks={} stime_ticks={} rss_kib={} rtt_ms={:.3} \
         min_rtt_ms={:.3} cwnd={} lost_packets={} sent_packets={} \
         udp_tx={} udp_rx={} cc={} streams={nstreams}",
        wall.as_secs_f64(),
        mib_per_sec(size, wall),
        handshake.as_secs_f64() * 1000.0,
        cpu.0.saturating_sub(cpu_start.0),
        cpu.1.saturating_sub(cpu_start.1),
        peak_rss_kib(),
        stats.path.rtt.as_secs_f64() * 1000.0,
        stats.path.min_rtt.as_secs_f64() * 1000.0,
        stats.path.cwnd,
        stats.path.lost_packets,
        stats.path.sent_packets,
        stats.udp_tx.datagrams,
        stats.udp_rx.datagrams,
        args.cc.as_str(),
    );
    conn.close(0u32.into(), b"bye");
    Ok(())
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

/// Q0-only verifier: skip certificate validation to isolate transport
/// performance. Production QUIC will pin the BLAKE3 certificate fingerprint
/// delivered over the SSH control channel.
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
