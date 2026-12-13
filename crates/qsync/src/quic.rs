//! QUIC data plane: one quinn connection with N bidirectional streams,
//! bridged to qsync-core's blocking [`DataStream`].
//!
//! The quinn endpoint runs on a multi-thread Tokio runtime owned by this
//! module. Worker threads call `Handle::block_on` for individual stream reads
//! and writes; the runtime's driver thread keeps the endpoint and connection
//! making progress. No async type crosses into `qsync-core`.

use std::future::Future;
use std::io::{self, Read, Write};
use std::mem::size_of;
use std::net::{Ipv4Addr, SocketAddr, ToSocketAddrs, UdpSocket};
use std::os::fd::{AsRawFd, FromRawFd};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bytes::Bytes;
use qsync_core::buffer::FrameBuffer;
use qsync_core::protocol::frame::{FRAME_HEADER_LEN, MAX_FRAME_PAYLOAD};
use qsync_core::transfer::{DataStream, StreamWrite};
use qsync_core::{QsyncError, Result};
use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use quinn::rustls;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};

const ALPN: &[u8] = b"qsync/1";
const SERVER_NAME: &str = "qsync";
const UDP_BUFFER: libc::c_int = 64 * 1024 * 1024;
const CONNECTION_WINDOW: u32 = 32 * 1024 * 1024;
const STREAM_WINDOW: u32 = 8 * 1024 * 1024;
const SEND_WINDOW: u64 = 32 * 1024 * 1024;
const MAX_BIDI_STREAMS: u32 = 64;
const ACCEPT_POLL_INTERVAL: Duration = Duration::from_millis(100);
const FRAME_STORAGE_LEN: usize = FRAME_HEADER_LEN + MAX_FRAME_PAYLOAD;
/// Bounded frame pool; in-flight frames are limited by the 32 MiB
/// connection window, so 64 buffers cover the steady state.
const FRAME_POOL_CAP: usize = 64;

/// Recycles frame storages after quinn drops the owned `Bytes`.
struct FramePool {
    storage_len: usize,
    cap: usize,
    free: Mutex<Vec<Vec<u8>>>,
}

impl FramePool {
    fn new(storage_len: usize, cap: usize) -> Self {
        Self {
            storage_len,
            cap,
            free: Mutex::new(Vec::with_capacity(cap)),
        }
    }

    fn checkout(&self) -> Vec<u8> {
        self.free
            .lock()
            .ok()
            .and_then(|mut free| free.pop())
            .unwrap_or_else(|| vec![0u8; self.storage_len])
    }

    fn recycle(&self, storage: Vec<u8>) {
        if storage.len() != self.storage_len {
            return;
        }
        if let Ok(mut free) = self.free.lock() {
            if free.len() < self.cap {
                free.push(storage);
            }
        }
    }
}

/// Owned frame storage handed to quinn without copying.
struct PooledFrame {
    storage: Option<Vec<u8>>,
    wire_len: usize,
    pool: Arc<FramePool>,
}

impl AsRef<[u8]> for PooledFrame {
    fn as_ref(&self) -> &[u8] {
        let storage = self.storage.as_deref().unwrap_or(&[]);
        &storage[..self.wire_len.min(storage.len())]
    }
}

impl Drop for PooledFrame {
    fn drop(&mut self) {
        if let Some(storage) = self.storage.take() {
            self.pool.recycle(storage);
        }
    }
}

/// A running QUIC server endpoint.
#[derive(Clone)]
pub struct QuicServer {
    // Runtime must outlive the endpoint and any connections; fields drop in
    // declaration order.
    endpoint: quinn::Endpoint,
    cert_hash: [u8; 32],
    port: u16,
    runtime: Arc<QuicRuntime>,
}

impl QuicServer {
    pub fn bind(port_range: Option<&str>, idle_timeout: Duration) -> Result<Self> {
        let runtime = QuicRuntime::new()?;
        let (socket, port) = bind_udp(port_range)?;
        let (server_config, cert_hash) = server_config(idle_timeout)?;
        let endpoint = runtime.block_on(async {
            let endpoint_runtime =
                quinn::default_runtime().ok_or_else(|| data_error("no async runtime"))?;
            quinn::Endpoint::new(
                quinn::EndpointConfig::default(),
                Some(server_config),
                socket,
                endpoint_runtime,
            )
            .map_err(|err| data_error(format!("create QUIC endpoint: {err}")))
        })?;
        Ok(Self {
            runtime,
            endpoint,
            cert_hash,
            port,
        })
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn cert_hash_hex(&self) -> String {
        hex::encode(self.cert_hash)
    }

    /// Close the endpoint and every connection on it.
    pub fn close(&self) {
        self.endpoint.close(0u32.into(), b"closed");
    }

    /// Accept one connection. The caller must keep the returned session alive
    /// for as long as the connection is needed.
    pub fn accept_connection(&self, cancel: &AtomicBool, timeout: Duration) -> Result<QuicSession> {
        let deadline = Instant::now() + timeout;
        let incoming = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(data_error("transfer cancelled"));
            }
            let remaining = remaining_until(deadline, timeout, "QUIC connection")?;
            match self
                .runtime
                .block_on_timeout_with(remaining.min(ACCEPT_POLL_INTERVAL), || {
                    self.endpoint.accept()
                }) {
                Ok(Some(incoming)) => break incoming,
                Ok(None) => return Err(data_error("QUIC endpoint closed")),
                Err(_) => continue,
            }
        };

        let remaining = remaining_until(deadline, timeout, "QUIC handshake")?;
        let connection = self
            .runtime
            .block_on_timeout(remaining, async move { incoming.await })
            .map_err(|_| data_error("timed out waiting for QUIC handshake"))?
            .map_err(|err| data_error(format!("QUIC handshake: {err}")))?;
        Ok(QuicSession {
            _endpoint: self.endpoint.clone(),
            connection,
            runtime: Arc::clone(&self.runtime),
            pool: Arc::new(FramePool::new(FRAME_STORAGE_LEN, FRAME_POOL_CAP)),
        })
    }
}

/// One QUIC connection shared by the client and server data paths.
pub struct QuicSession {
    // The runtime is declared last so it drops after the endpoint and
    // connection.
    _endpoint: quinn::Endpoint,
    connection: quinn::Connection,
    runtime: Arc<QuicRuntime>,
    pool: Arc<FramePool>,
}

impl QuicSession {
    /// Smoothed RTT observed after the handshake.
    pub fn rtt(&self) -> Duration {
        self.connection.rtt()
    }

    /// Packets the client detected as lost during the handshake.
    pub fn handshake_lost_packets(&self) -> u64 {
        self.connection.stats().path.lost_packets
    }

    /// Client side: open `parallel` bidirectional streams.
    pub fn open_streams(&self, parallel: usize, timeout: Duration) -> Result<Vec<DataStream>> {
        if parallel == 0 {
            return Err(data_error("QUIC needs at least one stream"));
        }
        let mut pairs = Vec::with_capacity(parallel);
        for _ in 0..parallel {
            let pair = self
                .runtime
                .block_on_timeout_with(timeout, || self.connection.open_bi())
                .map_err(|_| data_error("timed out opening QUIC stream"))?
                .map_err(|err| data_error(format!("open QUIC stream: {err}")))?;
            pairs.push(pair);
        }
        Ok(pairs
            .into_iter()
            .map(|(send, recv)| {
                build_data_stream(
                    &self.runtime,
                    &self.connection,
                    send,
                    recv,
                    Arc::clone(&self.pool),
                )
            })
            .collect())
    }

    /// Server side: accept `parallel` bidirectional streams.
    pub fn accept_streams(
        &self,
        parallel: usize,
        cancel: &AtomicBool,
        timeout: Duration,
    ) -> Result<Vec<DataStream>> {
        if parallel == 0 {
            return Err(data_error("QUIC needs at least one stream"));
        }
        let deadline = Instant::now() + timeout;
        let mut pairs = Vec::with_capacity(parallel);
        for _ in 0..parallel {
            loop {
                if cancel.load(Ordering::Relaxed) {
                    self.connection.close(0u32.into(), b"cancelled");
                    return Err(data_error("transfer cancelled"));
                }
                let remaining = remaining_until(deadline, timeout, "QUIC streams")?;
                match self
                    .runtime
                    .block_on_timeout_with(remaining.min(ACCEPT_POLL_INTERVAL), || {
                        self.connection.accept_bi()
                    }) {
                    Ok(Ok(pair)) => {
                        pairs.push(pair);
                        break;
                    }
                    Ok(Err(err)) => {
                        self.connection.close(0u32.into(), b"accept failed");
                        return Err(data_error(format!("accept QUIC stream: {err}")));
                    }
                    Err(_) => continue,
                }
            }
        }
        Ok(pairs
            .into_iter()
            .map(|(send, recv)| {
                build_data_stream(
                    &self.runtime,
                    &self.connection,
                    send,
                    recv,
                    Arc::clone(&self.pool),
                )
            })
            .collect())
    }
}

impl Drop for QuicSession {
    fn drop(&mut self) {
        self.connection.close(0u32.into(), b"done");
    }
}

/// Why a QUIC handshake failed.
pub enum ProbeError {
    /// Timeout or unreachable UDP path: `auto` may fall back to TCP.
    Fallback(QsyncError),
    /// Certificate, TLS, or protocol error: never fall back.
    Fatal(QsyncError),
}

impl ProbeError {
    pub fn into_error(self) -> QsyncError {
        match self {
            Self::Fallback(err) | Self::Fatal(err) => err,
        }
    }
}

/// Connect to a QUIC server, verify the pinned certificate hash, and open
/// `parallel` bidirectional streams.
pub fn connect(
    host: &str,
    port: u16,
    cert_hash: [u8; 32],
    parallel: usize,
    connect_timeout: Duration,
    idle_timeout: Duration,
) -> Result<(Vec<DataStream>, QuicSession)> {
    let session = probe(host, port, cert_hash, connect_timeout, idle_timeout)
        .map_err(ProbeError::into_error)?;
    let streams = session.open_streams(parallel, connect_timeout)?;
    Ok((streams, session))
}

/// Establish one QUIC connection and pin its certificate. The connection is
/// kept open so `auto` can measure the handshake and reuse it for the data
/// phase.
pub fn probe(
    host: &str,
    port: u16,
    cert_hash: [u8; 32],
    connect_timeout: Duration,
    idle_timeout: Duration,
) -> std::result::Result<QuicSession, ProbeError> {
    let addresses: Vec<SocketAddr> = (host, port)
        .to_socket_addrs()
        .map_err(|err| ProbeError::Fatal(data_error(format!("resolve {host}:{port}: {err}"))))?
        .collect();
    if addresses.is_empty() {
        return Err(ProbeError::Fatal(data_error(format!(
            "no addresses for {host}:{port}"
        ))));
    }

    let runtime = QuicRuntime::new().map_err(ProbeError::Fatal)?;
    let mut fatal = None;
    let mut fallback = None;
    for address in addresses {
        let cert_mismatch = Arc::new(AtomicBool::new(false));
        let socket = match bind_client_udp(address) {
            Ok(socket) => socket,
            Err(err) => {
                fatal = Some(err);
                continue;
            }
        };
        let endpoint = match client_endpoint(
            &runtime,
            socket,
            cert_hash,
            idle_timeout,
            Arc::clone(&cert_mismatch),
        ) {
            Ok(endpoint) => endpoint,
            Err(err) => {
                fatal = Some(err);
                continue;
            }
        };
        let connecting = match runtime.block_on(async {
            endpoint
                .connect(address, SERVER_NAME)
                .map_err(|err| data_error(format!("start QUIC connection: {err}")))
        }) {
            Ok(connecting) => connecting,
            Err(err) => {
                endpoint.close(0u32.into(), b"connect failed");
                fatal = Some(err);
                continue;
            }
        };

        match runtime.block_on_timeout(connect_timeout, connecting) {
            Ok(Ok(connection)) => {
                return Ok(QuicSession {
                    _endpoint: endpoint,
                    connection,
                    runtime: Arc::clone(&runtime),
                    pool: Arc::new(FramePool::new(FRAME_STORAGE_LEN, FRAME_POOL_CAP)),
                });
            }
            Ok(Err(err)) => {
                endpoint.close(0u32.into(), b"connect failed");
                match classify_probe_error(err, cert_mismatch.load(Ordering::SeqCst)) {
                    ProbeError::Fatal(err) => fatal = Some(err),
                    ProbeError::Fallback(err) => fallback = Some(err),
                }
            }
            Err(_) => {
                endpoint.close(0u32.into(), b"connect failed");
                fallback = Some(data_error(format!(
                    "QUIC handshake timed out after {connect_timeout:?}"
                )));
            }
        }
    }

    if let Some(err) = fatal {
        return Err(ProbeError::Fatal(err));
    }
    Err(ProbeError::Fallback(fallback.unwrap_or_else(|| {
        data_error(format!("could not connect to {host}:{port}"))
    })))
}

fn classify_probe_error(err: quinn::ConnectionError, cert_mismatch: bool) -> ProbeError {
    if cert_mismatch {
        return ProbeError::Fatal(data_error("QUIC certificate fingerprint mismatch"));
    }
    if matches!(
        err,
        quinn::ConnectionError::TimedOut | quinn::ConnectionError::Reset
    ) {
        ProbeError::Fallback(data_error(format!("QUIC handshake: {err}")))
    } else {
        ProbeError::Fatal(data_error(format!("QUIC handshake: {err}")))
    }
}

struct QuicRuntime {
    runtime: tokio::runtime::Runtime,
}

impl QuicRuntime {
    fn new() -> Result<Arc<Self>> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .thread_name("qsync-quic")
            .build()
            .map_err(|err| data_error(format!("create QUIC runtime: {err}")))?;
        Ok(Arc::new(Self { runtime }))
    }

    fn handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    fn block_on<F: Future>(&self, future: F) -> F::Output {
        self.handle().block_on(future)
    }

    fn block_on_timeout<F>(
        &self,
        duration: Duration,
        future: F,
    ) -> std::result::Result<F::Output, tokio::time::error::Elapsed>
    where
        F: Future,
    {
        // Construct the timeout inside the runtime context: tokio::time uses
        // the reactor at construction time.
        self.block_on(async move { tokio::time::timeout(duration, future).await })
    }

    fn block_on_timeout_with<F, Fut>(
        &self,
        duration: Duration,
        make: F,
    ) -> std::result::Result<Fut::Output, tokio::time::error::Elapsed>
    where
        F: FnOnce() -> Fut,
        Fut: Future,
    {
        self.block_on(async move { tokio::time::timeout(duration, make()).await })
    }
}

struct QuicReader {
    recv: quinn::RecvStream,
    runtime: Arc<QuicRuntime>,
}

impl Read for QuicReader {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        loop {
            let handle = self.runtime.handle();
            match handle.block_on(self.recv.read(buf)) {
                Ok(Some(0)) => continue,
                Ok(Some(n)) => return Ok(n),
                Ok(None) => return Ok(0),
                Err(err) => {
                    return Err(io::Error::other(format!("QUIC stream read: {err}")));
                }
            }
        }
    }
}

struct QuicWriter {
    send: Arc<Mutex<Option<quinn::SendStream>>>,
    runtime: Arc<QuicRuntime>,
    pool: Arc<FramePool>,
}

impl StreamWrite for QuicWriter {
    fn send_frame(&mut self, frame: &mut FrameBuffer) -> io::Result<()> {
        let (storage, wire_len) = frame.take_wire_storage();
        let replacement = self.pool.checkout();
        frame
            .replace_storage(replacement)
            .map_err(|err| io::Error::other(format!("QUIC frame storage: {err}")))?;

        let bytes = Bytes::from_owner(PooledFrame {
            storage: Some(storage),
            wire_len,
            pool: Arc::clone(&self.pool),
        });
        let mut guard = self
            .send
            .lock()
            .map_err(|_| io::Error::other("QUIC send stream lock poisoned"))?;
        let send = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("QUIC stream already finished"))?;
        let handle = self.runtime.handle();
        handle
            .block_on(send.write_chunk(bytes))
            .map_err(|err| io::Error::other(format!("QUIC stream write: {err}")))?;
        Ok(())
    }
}

impl Write for QuicWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let mut guard = self
            .send
            .lock()
            .map_err(|_| io::Error::other("QUIC send stream lock poisoned"))?;
        let send = guard
            .as_mut()
            .ok_or_else(|| io::Error::other("QUIC stream already finished"))?;
        let handle = self.runtime.handle();
        handle
            .block_on(send.write_all(buf))
            .map_err(|err| io::Error::other(format!("QUIC stream write: {err}")))?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Drop for QuicWriter {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.send.lock() {
            if let Some(mut send) = guard.take() {
                let _ = send.finish();
            }
        }
    }
}

fn build_data_stream(
    runtime: &Arc<QuicRuntime>,
    connection: &quinn::Connection,
    send: quinn::SendStream,
    recv: quinn::RecvStream,
    pool: Arc<FramePool>,
) -> DataStream {
    let send = Arc::new(Mutex::new(Some(send)));
    let writer_send = Arc::clone(&send);
    let finish_send = Arc::clone(&send);
    let shutdown_connection = connection.clone();
    DataStream::with_boxed_writer(
        Box::new(QuicReader {
            runtime: Arc::clone(runtime),
            recv,
        }),
        Box::new(QuicWriter {
            runtime: Arc::clone(runtime),
            send: writer_send,
            pool,
        }),
        Arc::new(move || {
            if let Ok(mut guard) = finish_send.lock() {
                if let Some(mut send) = guard.take() {
                    let _ = send.finish();
                }
            }
        }),
        Arc::new(move || {
            shutdown_connection.close(0u32.into(), b"cancelled");
        }),
    )
}

fn transport_config(idle_timeout: Duration) -> Result<Arc<quinn::TransportConfig>> {
    let mut transport = quinn::TransportConfig::default();
    transport.congestion_controller_factory(Arc::new(quinn::congestion::BbrConfig::default()));
    transport.max_concurrent_bidi_streams(quinn::VarInt::from_u32(MAX_BIDI_STREAMS));
    transport.max_concurrent_uni_streams(quinn::VarInt::from_u32(0));
    transport.receive_window(quinn::VarInt::from_u32(CONNECTION_WINDOW));
    transport.stream_receive_window(quinn::VarInt::from_u32(STREAM_WINDOW));
    transport.send_window(SEND_WINDOW);
    transport.max_idle_timeout(Some(
        quinn::IdleTimeout::try_from(idle_timeout)
            .map_err(|err| data_error(format!("QUIC idle timeout: {err:?}")))?,
    ));
    Ok(Arc::new(transport))
}

fn server_config(idle_timeout: Duration) -> Result<(quinn::ServerConfig, [u8; 32])> {
    let certified = rcgen::generate_simple_self_signed(vec![SERVER_NAME.into()])
        .map_err(|err| data_error(format!("generate QUIC certificate: {err}")))?;
    let cert_der = certified.cert.der().to_vec();
    let cert_hash = *blake3::hash(&cert_der).as_bytes();
    let cert = CertificateDer::from(cert_der);
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(certified.key_pair.serialize_der()));
    let mut crypto = rustls::ServerConfig::builder_with_provider(ring_provider())
        .with_safe_default_protocol_versions()
        .map_err(|err| data_error(format!("server TLS versions: {err}")))?
        .with_no_client_auth()
        .with_single_cert(vec![cert], key)
        .map_err(|err| data_error(format!("server TLS config: {err}")))?;
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic_crypto = QuicServerConfig::try_from(crypto)
        .map_err(|err| data_error(format!("QUIC server crypto: {err:?}")))?;
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(quic_crypto));
    config.transport_config(transport_config(idle_timeout)?);
    Ok((config, cert_hash))
}

fn client_endpoint(
    runtime: &QuicRuntime,
    socket: UdpSocket,
    cert_hash: [u8; 32],
    idle_timeout: Duration,
    cert_mismatch: Arc<AtomicBool>,
) -> Result<quinn::Endpoint> {
    let provider = ring_provider();
    let mut crypto = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .map_err(|err| data_error(format!("client TLS versions: {err}")))?
        .dangerous()
        .with_custom_certificate_verifier(PinnedVerifier::new(cert_hash, provider, cert_mismatch))
        .with_no_client_auth();
    crypto.alpn_protocols = vec![ALPN.to_vec()];
    let quic_crypto = QuicClientConfig::try_from(crypto)
        .map_err(|err| data_error(format!("QUIC client crypto: {err:?}")))?;
    let mut config = quinn::ClientConfig::new(Arc::new(quic_crypto));
    config.transport_config(transport_config(idle_timeout)?);
    runtime.block_on(async {
        let endpoint_runtime =
            quinn::default_runtime().ok_or_else(|| data_error("no async runtime"))?;
        let mut endpoint = quinn::Endpoint::new(
            quinn::EndpointConfig::default(),
            None,
            socket,
            endpoint_runtime,
        )
        .map_err(|err| data_error(format!("create QUIC client endpoint: {err}")))?;
        endpoint.set_default_client_config(config);
        Ok(endpoint)
    })
}

fn bind_udp(port_range: Option<&str>) -> Result<(UdpSocket, u16)> {
    let ports: Vec<u16> = match port_range {
        Some(range) => {
            let (start, end) = parse_port_range(range)?;
            (start..=end).collect()
        }
        None => vec![0],
    };

    let mut last_error = None;
    let mut ipv6_unavailable = false;
    for &port in &ports {
        match bind_udp_dual_stack(port) {
            Ok(socket) => {
                let actual = socket
                    .local_addr()
                    .map_err(|err| data_error(format!("get UDP address: {err}")))?
                    .port();
                return Ok((socket, actual));
            }
            Err(err) if is_ipv6_unavailable(&err) => {
                ipv6_unavailable = true;
                break;
            }
            Err(err) => last_error = Some(err),
        }
    }
    if ipv6_unavailable {
        tracing::debug!("IPv6 unavailable, binding QUIC on IPv4 only");
        for &port in &ports {
            match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)) {
                Ok(socket) => {
                    set_udp_buffers(&socket);
                    let actual = socket
                        .local_addr()
                        .map_err(|err| data_error(format!("get UDP address: {err}")))?
                        .port();
                    return Ok((socket, actual));
                }
                Err(err) => last_error = Some(err),
            }
        }
    }

    let detail = last_error
        .map(|err| err.to_string())
        .unwrap_or_else(|| "empty range".into());
    match port_range {
        Some(range) => Err(data_error(format!(
            "no free UDP port in range {range}: {detail}"
        ))),
        None => Err(data_error(format!("bind QUIC UDP socket: {detail}"))),
    }
}

/// Bind an IPv6 wildcard UDP socket with `IPV6_V6ONLY` cleared so one socket
/// accepts IPv4 and IPv6 QUIC packets.
fn bind_udp_dual_stack(port: u16) -> io::Result<UdpSocket> {
    // SAFETY: the socket is owned here until `from_raw_fd` succeeds; every
    // early return closes it. The sockaddr and option pointers are valid for
    // their stated lengths.
    unsafe {
        let fd = libc::socket(libc::AF_INET6, libc::SOCK_DGRAM, libc::IPPROTO_UDP);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let v6only: libc::c_int = 0;
        if libc::setsockopt(
            fd,
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            &v6only as *const libc::c_int as *const libc::c_void,
            size_of::<libc::c_int>() as libc::socklen_t,
        ) < 0
        {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        let addr = libc::sockaddr_in6 {
            sin6_family: libc::AF_INET6 as libc::sa_family_t,
            sin6_port: port.to_be(),
            sin6_flowinfo: 0,
            sin6_addr: libc::in6_addr { s6_addr: [0; 16] },
            sin6_scope_id: 0,
        };
        if libc::bind(
            fd,
            &addr as *const libc::sockaddr_in6 as *const libc::sockaddr,
            size_of::<libc::sockaddr_in6>() as libc::socklen_t,
        ) < 0
        {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        let socket = UdpSocket::from_raw_fd(fd);
        set_udp_buffers(&socket);
        Ok(socket)
    }
}

fn bind_client_udp(address: SocketAddr) -> Result<UdpSocket> {
    let bind: SocketAddr = if address.is_ipv4() {
        SocketAddr::from((Ipv4Addr::UNSPECIFIED, 0))
    } else {
        "[::]:0"
            .parse()
            .map_err(|err| data_error(format!("parse IPv6 bind address: {err}")))?
    };
    let socket =
        UdpSocket::bind(bind).map_err(|err| data_error(format!("bind QUIC client UDP: {err}")))?;
    set_udp_buffers(&socket);
    Ok(socket)
}

fn set_udp_buffers(socket: &UdpSocket) {
    let size = UDP_BUFFER;
    for option in [libc::SO_RCVBUF, libc::SO_SNDBUF] {
        // SAFETY: `socket` owns a valid fd; the option value is a c_int.
        let rc = unsafe {
            libc::setsockopt(
                socket.as_raw_fd(),
                libc::SOL_SOCKET,
                option,
                &size as *const libc::c_int as *const libc::c_void,
                size_of::<libc::c_int>() as libc::socklen_t,
            )
        };
        if rc != 0 {
            tracing::warn!(
                error = %io::Error::last_os_error(),
                "failed to enlarge QUIC UDP socket buffer"
            );
        }
    }

    let mut effective: libc::c_int = 0;
    let mut len = size_of::<libc::c_int>() as libc::socklen_t;
    // SAFETY: `socket` owns a valid fd; `effective` and `len` are valid
    // out-parameters for getsockopt.
    let rc = unsafe {
        libc::getsockopt(
            socket.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_RCVBUF,
            &mut effective as *mut libc::c_int as *mut libc::c_void,
            &mut len,
        )
    };
    let expected = UDP_BUFFER * 2;
    if rc == 0 && effective < expected {
        tracing::warn!(
            effective,
            expected,
            "UDP receive buffer capped by net.core.rmem_max; QUIC throughput may suffer"
        );
    }
}

fn parse_port_range(range: &str) -> Result<(u16, u16)> {
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| QsyncError::Config("port range must be A-B".into()))?;
    let start = start
        .parse::<u16>()
        .map_err(|_| QsyncError::Config(format!("invalid port range {range:?}")))?;
    let end = end
        .parse::<u16>()
        .map_err(|_| QsyncError::Config(format!("invalid port range {range:?}")))?;
    if start == 0 || start > end {
        return Err(QsyncError::Config(format!("invalid port range {range:?}")));
    }
    Ok((start, end))
}

fn is_ipv6_unavailable(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EAFNOSUPPORT) | Some(libc::EPROTONOSUPPORT) | Some(libc::EADDRNOTAVAIL)
    )
}

fn remaining_until(deadline: Instant, timeout: Duration, what: &str) -> Result<Duration> {
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        Err(data_error(format!(
            "timed out after {timeout:?} waiting for {what}"
        )))
    } else {
        Ok(left)
    }
}

fn data_error(message: impl Into<String>) -> QsyncError {
    QsyncError::DataConnection(message.into())
}

#[allow(deprecated)]
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    Arc::new(rustls::crypto::ring::default_provider())
}

/// Verify that the server certificate DER has the BLAKE3 hash delivered over
/// the SSH control channel, then use rustls's normal signature checks.
#[derive(Debug)]
struct PinnedVerifier {
    expected: [u8; 32],
    provider: Arc<rustls::crypto::CryptoProvider>,
    cert_mismatch: Arc<AtomicBool>,
}

impl PinnedVerifier {
    fn new(
        expected: [u8; 32],
        provider: Arc<rustls::crypto::CryptoProvider>,
        cert_mismatch: Arc<AtomicBool>,
    ) -> Arc<Self> {
        Arc::new(Self {
            expected,
            provider,
            cert_mismatch,
        })
    }
}

impl rustls::client::danger::ServerCertVerifier for PinnedVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let actual = blake3::hash(end_entity.as_ref());
        if actual.as_bytes() != &self.expected {
            self.cert_mismatch.store(true, Ordering::SeqCst);
            return Err(rustls::Error::General(
                "QUIC certificate fingerprint mismatch".into(),
            ));
        }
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
            &self.provider.signature_verification_algorithms,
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
            &self.provider.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.provider
            .signature_verification_algorithms
            .supported_schemes()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::client::danger::ServerCertVerifier;

    #[test]
    fn frame_pool_recycles_storage_after_bytes_drop() {
        let pool = Arc::new(FramePool::new(64, 2));
        let storage = pool.checkout();
        assert_eq!(storage.len(), 64);
        let bytes = Bytes::from_owner(PooledFrame {
            storage: Some(storage),
            wire_len: 10,
            pool: Arc::clone(&pool),
        });
        assert_eq!(bytes.len(), 10);
        assert_eq!(pool.free.lock().unwrap().len(), 0);
        drop(bytes);
        assert_eq!(pool.free.lock().unwrap().len(), 1);
    }

    #[test]
    fn probe_errors_only_fall_back_for_timeouts_and_resets() {
        assert!(matches!(
            classify_probe_error(quinn::ConnectionError::TimedOut, false),
            ProbeError::Fallback(_)
        ));
        assert!(matches!(
            classify_probe_error(quinn::ConnectionError::Reset, false),
            ProbeError::Fallback(_)
        ));
        assert!(matches!(
            classify_probe_error(quinn::ConnectionError::TimedOut, true),
            ProbeError::Fatal(_)
        ));
        assert!(matches!(
            classify_probe_error(quinn::ConnectionError::VersionMismatch, false),
            ProbeError::Fatal(_)
        ));
    }

    #[test]
    fn pinned_verifier_accepts_only_the_expected_hash() {
        let certified = rcgen::generate_simple_self_signed(vec![SERVER_NAME.into()]).unwrap();
        let cert = CertificateDer::from(certified.cert.der().to_vec());
        let hash = *blake3::hash(cert.as_ref()).as_bytes();
        let name = ServerName::try_from(SERVER_NAME).unwrap();
        let provider = ring_provider();

        let mismatch = Arc::new(AtomicBool::new(false));
        let matching = PinnedVerifier::new(hash, provider.clone(), Arc::clone(&mismatch));
        assert!(
            matching
                .verify_server_cert(&cert, &[], &name, &[], UnixTime::now())
                .is_ok()
        );
        assert!(!mismatch.load(Ordering::SeqCst));

        let mismatch = Arc::new(AtomicBool::new(false));
        let wrong = PinnedVerifier::new([0u8; 32], provider, Arc::clone(&mismatch));
        assert!(
            wrong
                .verify_server_cert(&cert, &[], &name, &[], UnixTime::now())
                .is_err()
        );
        assert!(mismatch.load(Ordering::SeqCst));
    }
}
