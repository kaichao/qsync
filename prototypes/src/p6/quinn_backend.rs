use std::fs::File;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use qsync_core::protocol::frame::FRAME_HEADER_LEN;
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::rustls;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

use super::common::{
    ALPN, BARRIER_TIMEOUT, Backend, CONNECT_TIMEOUT, Cc, ConnStats, FRAME_PAYLOAD, OK_TIMEOUT,
    STREAM_ACCEPT_TIMEOUT, bind_udp, load_frame, parse_frames, thread_cpu_ns,
};

pub struct QuinnBackend;

impl Backend for QuinnBackend {
    const NAME: &'static str = "quinn";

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
            cert_der,
            key_der,
            barrier,
        ))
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
        cert_der: Arc<Vec<u8>>,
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
            cert_der,
            barrier,
        ))
    }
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
    cert_der: Arc<Vec<u8>>,
    key_der: Arc<Vec<u8>>,
    barrier: Arc<tokio::sync::Barrier>,
) -> Result<ConnStats> {
    let socket = bind_udp(addr, buffer_mib)?;
    let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
    let endpoint = quinn::Endpoint::new(
        quinn::EndpointConfig::default(),
        Some(server_config(cc, &cert_der, &key_der)?),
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

    tokio::time::timeout(BARRIER_TIMEOUT, barrier.wait())
        .await
        .context("timed out waiting for peer connections")?;
    let started = Instant::now();
    let cpu_start = thread_cpu_ns()?;

    let mut senders = Vec::with_capacity(stream_count as usize);
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..stream_count {
        let (send, recv) = tokio::time::timeout(STREAM_ACCEPT_TIMEOUT, conn.accept_bi())
            .await
            .context("timed out waiting for QUIC stream")?
            .map_err(|err| anyhow!("accept QUIC stream: {err}"))?;
        senders.push(send);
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
    drop(senders);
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
    cert_der: Arc<Vec<u8>>,
    barrier: Arc<tokio::sync::Barrier>,
) -> Result<ConnStats> {
    let endpoint = client_endpoint(cc, buffer_mib, &cert_der)?;
    let connect_started = Instant::now();
    let conn = tokio::time::timeout(CONNECT_TIMEOUT, endpoint.connect(addr, "qsync")?)
        .await
        .context("QUIC handshake timeout")?
        .map_err(|err| anyhow!("QUIC handshake: {err}"))?;
    let handshake_ms = connect_started.elapsed().as_secs_f64() * 1000.0;

    let mut senders = Vec::with_capacity(stream_count as usize);
    let mut receivers = Vec::with_capacity(stream_count as usize);
    for _ in 0..stream_count {
        let (send, recv) = conn
            .open_bi()
            .await
            .map_err(|err| anyhow!("open QUIC stream: {err}"))?;
        senders.push(send);
        receivers.push(recv);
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
    drop(receivers);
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

fn server_config(cc: Cc, cert_der: &[u8], key_der: &[u8]) -> Result<quinn::ServerConfig> {
    let cert = CertificateDer::from(cert_der.to_vec());
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key_der.to_vec()));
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

fn client_endpoint(cc: Cc, buffer_mib: u64, cert_der: &[u8]) -> Result<quinn::Endpoint> {
    let bind: SocketAddr = "0.0.0.0:0".parse().context("client bind address")?;
    let socket = bind_udp(bind, buffer_mib)?;
    let runtime = quinn::default_runtime().ok_or_else(|| anyhow!("no async runtime"))?;
    let mut endpoint =
        quinn::Endpoint::new(quinn::EndpointConfig::default(), None, socket, runtime)
            .context("create QUIC client endpoint")?;
    let cert = CertificateDer::from(cert_der.to_vec());
    let mut roots = rustls::RootCertStore::empty();
    roots
        .add(cert)
        .map_err(|err| anyhow!("add root certificate: {err}"))?;
    let mut crypto = rustls::ClientConfig::builder_with_provider(ring_provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| anyhow!("client TLS versions: {err}"))?
        .with_root_certificates(roots)
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic_crypto =
        QuicClientConfig::try_from(crypto).map_err(|err| anyhow!("QUIC client crypto: {err:?}"))?;
    let mut config = quinn::ClientConfig::new(Arc::new(quic_crypto));
    config.transport_config(transport_config(cc)?);
    endpoint.set_default_client_config(config);
    Ok(endpoint)
}

#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}
