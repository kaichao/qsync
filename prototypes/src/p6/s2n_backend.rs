use std::fs::File;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use bytes::Bytes;
use qsync_core::protocol::frame::FRAME_HEADER_LEN;
use s2n_quic::client::Connect;
use s2n_quic::provider::congestion_controller;
use s2n_quic::provider::io::tokio::Builder as IoBuilder;
use s2n_quic::provider::limits::Limits;
use s2n_quic::stream::{ReceiveStream, SendStream};

use super::common::{
    ALPN, BARRIER_TIMEOUT, Backend, CONNECT_TIMEOUT, Cc, ConnStats, FRAME_PAYLOAD, OK_TIMEOUT,
    STREAM_ACCEPT_TIMEOUT, load_frame, parse_frames, thread_cpu_ns,
};

pub struct S2nBackend;

impl Backend for S2nBackend {
    const NAME: &'static str = "s2n";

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

fn limits() -> Result<Limits> {
    Limits::new()
        .with_max_idle_timeout(Duration::from_secs(60))
        .and_then(|l| l.with_data_window(32 * 1024 * 1024))
        .and_then(|l| l.with_bidirectional_local_data_window(8 * 1024 * 1024))
        .and_then(|l| l.with_bidirectional_remote_data_window(8 * 1024 * 1024))
        .and_then(|l| l.with_max_open_local_bidirectional_streams(64))
        .and_then(|l| l.with_max_open_remote_bidirectional_streams(64))
        .and_then(|l| l.with_max_open_local_unidirectional_streams(8))
        .and_then(|l| l.with_max_open_remote_unidirectional_streams(8))
        .map_err(|err| anyhow!("s2n limits: {err}"))
}

fn io_provider(
    addr: SocketAddr,
    buffer_mib: u64,
) -> Result<s2n_quic::provider::io::tokio::Provider> {
    let size = (buffer_mib * 1024 * 1024) as usize;
    IoBuilder::default()
        .with_receive_address(addr)
        .and_then(|b| b.with_recv_buffer_size(size))
        .and_then(|b| b.with_send_buffer_size(size))
        .and_then(|b| b.build())
        .with_context(|| format!("build s2n IO provider for {addr}"))
}

fn server_tls(cert_der: &[u8], key_der: &[u8]) -> Result<s2n_quic::provider::tls::default::Server> {
    let builder = s2n_quic::provider::tls::default::Server::builder()
        .with_certificate(cert_der.to_vec(), key_der.to_vec())
        .map_err(|err| anyhow!("s2n server TLS certificate: {err}"))?;
    let builder = builder
        .with_application_protocols(std::iter::once(ALPN))
        .map_err(|err| anyhow!("s2n server ALPN: {err}"))?;
    builder
        .build()
        .map_err(|err| anyhow!("s2n server TLS: {err}"))
}

fn client_tls(cert_der: &[u8]) -> Result<s2n_quic::provider::tls::default::Client> {
    let builder = s2n_quic::provider::tls::default::Client::builder()
        .with_certificate(cert_der.to_vec())
        .map_err(|err| anyhow!("s2n client TLS certificate: {err}"))?;
    let builder = builder
        .with_application_protocols(std::iter::once(ALPN))
        .map_err(|err| anyhow!("s2n client ALPN: {err}"))?;
    builder
        .build()
        .map_err(|err| anyhow!("s2n client TLS: {err}"))
}

fn congestion_controller(cc: Cc) -> Result<s2n_quic::provider::congestion_controller::Bbr> {
    match cc {
        Cc::Bbr => Ok(congestion_controller::Bbr::default()),
        Cc::Cubic => bail!("s2n backend only enables BBR in this prototype"),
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
    let tls = server_tls(&cert_der, &key_der)?;
    let io = io_provider(addr, buffer_mib)?;
    let mut server = s2n_quic::Server::builder()
        .with_tls(tls)
        .map_err(|err| anyhow!("s2n server tls provider: {err}"))?
        .with_io(io)
        .map_err(|err| anyhow!("s2n server io provider: {err}"))?
        .with_limits(limits()?)
        .map_err(|err| anyhow!("s2n server limits: {err}"))?
        .with_congestion_controller(congestion_controller(cc)?)
        .map_err(|err| anyhow!("s2n server congestion controller: {err}"))?
        .start()
        .map_err(|err| anyhow!("start s2n server: {err}"))?;

    let conn = tokio::time::timeout(STREAM_ACCEPT_TIMEOUT, server.accept())
        .await
        .context("timed out waiting for QUIC connection")?
        .ok_or_else(|| anyhow!("s2n server closed"))?;
    let (mut handle, mut acceptor) = conn.split();

    tokio::time::timeout(BARRIER_TIMEOUT, barrier.wait())
        .await
        .context("timed out waiting for peer connections")?;
    let started = Instant::now();
    let cpu_start = thread_cpu_ns()?;

    let mut senders = Vec::with_capacity(stream_count as usize);
    let mut tasks = tokio::task::JoinSet::new();
    for _ in 0..stream_count {
        let stream = tokio::time::timeout(
            STREAM_ACCEPT_TIMEOUT,
            acceptor.accept_bidirectional_stream(),
        )
        .await
        .context("timed out waiting for QUIC stream")?
        .map_err(|err| anyhow!("accept QUIC stream: {err}"))?
        .ok_or_else(|| anyhow!("s2n connection closed while accepting streams"))?;
        let (recv, send) = stream.split();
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

    let mut ok = handle
        .open_send_stream()
        .await
        .map_err(|err| anyhow!("open OK stream: {err}"))?;
    ok.send(Bytes::from_static(b"OK"))
        .await
        .map_err(|err| anyhow!("write OK: {err}"))?;
    ok.finish().map_err(|err| anyhow!("finish OK: {err}"))?;
    tokio::time::sleep(Duration::from_secs(2)).await;
    drop(senders);
    Ok(ConnStats {
        index,
        bytes: received,
        streams: stream_count,
        handshake_ms: 0.0,
        cpu_ns,
        rtt_ms: 0.0,
        min_rtt_ms: 0.0,
        cwnd: 0,
        lost_packets: 0,
        sent_packets: 0,
        udp_tx: 0,
        udp_rx: 0,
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
    let tls = client_tls(&cert_der)?;
    let bind: SocketAddr = "0.0.0.0:0".parse().context("client bind address")?;
    let io = io_provider(bind, buffer_mib)?;
    let client = s2n_quic::Client::builder()
        .with_tls(tls)
        .map_err(|err| anyhow!("s2n client tls provider: {err}"))?
        .with_io(io)
        .map_err(|err| anyhow!("s2n client io provider: {err}"))?
        .with_limits(limits()?)
        .map_err(|err| anyhow!("s2n client limits: {err}"))?
        .with_congestion_controller(congestion_controller(cc)?)
        .map_err(|err| anyhow!("s2n client congestion controller: {err}"))?
        .start()
        .map_err(|err| anyhow!("start s2n client: {err}"))?;

    let connect_started = Instant::now();
    let conn = tokio::time::timeout(
        CONNECT_TIMEOUT,
        client.connect(Connect::new(addr).with_server_name("qsync")),
    )
    .await
    .context("QUIC handshake timeout")?
    .map_err(|err| anyhow!("QUIC handshake: {err}"))?;
    let handshake_ms = connect_started.elapsed().as_secs_f64() * 1000.0;
    let (mut handle, mut acceptor) = conn.split();

    let mut senders = Vec::with_capacity(stream_count as usize);
    let mut receivers = Vec::with_capacity(stream_count as usize);
    for _ in 0..stream_count {
        let stream = handle
            .open_bidirectional_stream()
            .await
            .map_err(|err| anyhow!("open QUIC stream: {err}"))?;
        let (recv, send) = stream.split();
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

    let mut ok = tokio::time::timeout(OK_TIMEOUT, acceptor.accept_receive_stream())
        .await
        .context("timed out waiting for server OK")?
        .map_err(|err| anyhow!("accept OK stream: {err}"))?
        .ok_or_else(|| anyhow!("s2n connection closed before OK"))?;
    let mut ok_data = Vec::new();
    while let Some(chunk) = ok
        .receive()
        .await
        .map_err(|err| anyhow!("read OK: {err}"))?
    {
        ok_data.extend_from_slice(&chunk);
        if ok_data.len() > 64 {
            break;
        }
    }
    if !ok_data.starts_with(b"OK") {
        bail!(
            "unexpected server OK: {:?}",
            String::from_utf8_lossy(&ok_data)
        );
    }

    let finished = Instant::now();
    let cpu_ns = thread_cpu_ns()?.saturating_sub(cpu_start);
    drop(receivers);
    Ok(ConnStats {
        index,
        bytes: sent,
        streams: stream_count,
        handshake_ms,
        cpu_ns,
        rtt_ms: 0.0,
        min_rtt_ms: 0.0,
        cwnd: 0,
        lost_packets: 0,
        sent_packets: 0,
        udp_tx: 0,
        udp_rx: 0,
        started,
        finished,
    })
}

async fn read_stream(mut recv: ReceiveStream, output: Arc<File>) -> Result<u64> {
    let mut pending = Vec::with_capacity(FRAME_HEADER_LEN + FRAME_PAYLOAD);
    let mut received = 0u64;
    while let Some(chunk) = recv
        .receive()
        .await
        .map_err(|err| anyhow!("read QUIC stream: {err}"))?
    {
        pending.extend_from_slice(&chunk);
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
    send: &mut SendStream,
) -> Result<u64> {
    let mut pending = Vec::with_capacity(FRAME_HEADER_LEN + FRAME_PAYLOAD);
    let mut frame_index = first_frame;
    let mut sent = 0u64;
    while frame_index < nframes {
        load_frame(&file, size, frame_index, &mut pending)?;
        sent += (pending.len() - FRAME_HEADER_LEN) as u64;
        let data = Bytes::copy_from_slice(&pending);
        send.send(data)
            .await
            .map_err(|err| anyhow!("write QUIC stream: {err}"))?;
        frame_index += stride;
    }
    send.finish()
        .map_err(|err| anyhow!("finish QUIC stream: {err}"))?;
    Ok(sent)
}
