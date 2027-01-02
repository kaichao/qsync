use std::io::{self, BufReader, BufWriter, Read, Write};
use std::mem;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::os::fd::FromRawFd;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver as MpscReceiver, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use qsync_core::protocol::control::{
    ControlMessage, PROTOCOL_VERSION, QuicInfo, ResultStatus, TOKEN_BYTES, Transport, random_token,
    read_message, write_message,
};
use qsync_core::transfer::DataStream;
use qsync_core::transfer::receiver::{Receiver, ReceiverOptions, ReceiverWriteMode};
use qsync_core::{QsyncError, Result};

use crate::cli::{ServerArgs, ServerMode, ServerTransport, WriteMode};
use crate::quic::{QuicServer, QuicSession, QuicShard};

pub fn run(args: ServerArgs) -> Result<()> {
    match args.mode()? {
        ServerMode::Stdio => run_stdio(args),
        ServerMode::Serve => crate::persistent::serve(args),
        ServerMode::Start => crate::persistent::start(args),
        ServerMode::Stop => crate::persistent::stop(&args),
        ServerMode::Attach => crate::persistent::attach(&args),
    }
}

fn receiver_write_mode(mode: WriteMode) -> ReceiverWriteMode {
    match mode {
        WriteMode::Buffered => ReceiverWriteMode::Buffered,
        WriteMode::Direct => ReceiverWriteMode::Direct,
    }
}

fn receiver_write_mode_name(mode: ReceiverWriteMode) -> &'static str {
    match mode {
        ReceiverWriteMode::Buffered => "buffered",
        ReceiverWriteMode::Direct => "direct",
    }
}

fn run_stdio(args: ServerArgs) -> Result<()> {
    let mut output = BufWriter::new(std::io::stdout().lock());
    let cancel = Arc::new(AtomicBool::new(false));
    run_transport_session(&args, std::io::stdin(), &mut output, cancel)
}

/// Bind the session data transports, send `Ready`, and run one transfer.
/// Shared by the one-shot stdio server and persistent server sessions.
pub(crate) fn run_transport_session<R, W>(
    args: &ServerArgs,
    input: R,
    output: &mut W,
    cancel: Arc<AtomicBool>,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write,
{
    let token = random_token()?;
    let want_tcp = matches!(args.transport, ServerTransport::Tcp | ServerTransport::Both);
    let want_quic = matches!(
        args.transport,
        ServerTransport::Quic | ServerTransport::Both
    );

    let listener = if want_tcp {
        match bind_listener(args.port_range.as_deref()) {
            Ok(listener) => {
                // Set listener buffers before Ready so window scaling is
                // negotiated with the requested receiver window.
                crate::tcp::apply_socket_buffer(&listener, args.tcp_socket_buffer, "listener");
                Some(listener)
            }
            Err(err) => {
                send_error(output, &err);
                return Err(err);
            }
        }
    } else {
        None
    };

    let quic = if want_quic {
        let udp_buffer = qsync_core::resource::quic_udp_buffer_per_connection(
            args.quic_udp_buffer,
            args.quic_connections,
        );
        match QuicServer::bind(
            args.port_range.as_deref(),
            args.idle_timeout,
            args.quic_connections,
            udp_buffer,
        ) {
            Ok(server) => Some(server),
            Err(err) if matches!(args.transport, ServerTransport::Both) => {
                tracing::warn!(error = %err, "QUIC setup failed; serving TCP only");
                None
            }
            Err(err) => {
                send_error(output, &err);
                return Err(err);
            }
        }
    } else {
        None
    };

    if listener.is_none() && quic.is_none() {
        let err = QsyncError::Internal("no data transport available".into());
        send_error(output, &err);
        return Err(err);
    }

    // Close endpoints and join the QUIC probe thread on every exit path.
    // For a successful QUIC transfer this runs after the control result has
    // been sent.
    let mut guard = TransportGuard {
        quic: quic.as_ref(),
        probe: None,
    };

    let tcp_port = match &listener {
        Some(listener) => Some(
            listener
                .local_addr()
                .map_err(|err| QsyncError::Ssh(format!("get data listener address: {err}")))?
                .port(),
        ),
        None => None,
    };
    let quic_info = quic.as_ref().map(|server| QuicInfo {
        ports: server.ports(),
        cert_hash: server.cert_hash_hex(),
        connections: server.connections() as u8,
    });

    let control = ControlReader::spawn(input, Arc::clone(&cancel))?;
    write_message(
        output,
        &ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: hex::encode(token),
            tcp_port,
            quic: quic_info,
        },
    )
    .map_err(control_io)?;
    if let Some(port) = tcp_port {
        tracing::debug!(port, "sent ready");
    } else if let Some(quic) = &quic {
        tracing::debug!(quic_ports = ?quic.ports(), "sent ready");
    }

    // In `both` mode the client probes QUIC before sending `file_info`.
    // Accept the first shard in the background and hold it for the data
    // phase; the guard joins the thread before the session ends.
    if matches!(args.transport, ServerTransport::Both) {
        if let Some(server) = quic.as_ref() {
            match ProbeAccept::spawn(server, Arc::clone(&cancel)) {
                Ok(probe) => guard.probe = Some(probe),
                Err(err) => {
                    send_error(output, &err);
                    return Err(err);
                }
            }
        }
    }

    serve_after_ready(
        args,
        &control,
        output,
        token,
        listener,
        quic.as_ref(),
        guard.probe.as_ref().map(ProbeAccept::receiver),
    )
}

/// Local receiver overrides for `qsync receive`. The remote sender sends a
/// placeholder path/overwrite in `FileInfo`; the local receiver always uses
/// the user-supplied local destination and overwrite flag.
pub(crate) struct ReceiveOverrides {
    pub dest_path: PathBuf,
    pub overwrite: bool,
}

/// Bind a receive data listener. `None` keeps the dual-stack wildcard
/// behavior used by direct/auto receivers; an explicit address binds that
/// IP (loopback for `--data-path ssh`). `--port-range` selects a port from
/// the range instead of an ephemeral port.
pub(crate) fn bind_receive_listener(
    bind_addr: Option<IpAddr>,
    port_range: Option<&str>,
) -> Result<TcpListener> {
    match bind_addr {
        None => bind_listener(port_range),
        Some(ip) => bind_listener_on(ip, port_range),
    }
}

fn bind_listener_on(ip: IpAddr, port_range: Option<&str>) -> Result<TcpListener> {
    let ports: Vec<u16> = match port_range {
        Some(range) => {
            let (start, end) = parse_port_range(range)?;
            (start..=end).collect()
        }
        None => vec![0],
    };
    let mut last_error = None;
    for &port in &ports {
        match TcpListener::bind(SocketAddr::new(ip, port)) {
            Ok(listener) => return Ok(listener),
            Err(err) => last_error = Some(err),
        }
    }
    let detail = last_error
        .map(|err| err.to_string())
        .unwrap_or_else(|| "empty range".into());
    Err(match port_range {
        Some(range) => {
            QsyncError::DataConnection(format!("no free port in range {range} on {ip}: {detail}"))
        }
        None => QsyncError::DataConnection(format!("bind receive data listener on {ip}: {detail}")),
    })
}

/// Pre-bound receive listener and optional QUIC bind address.
pub(crate) struct ReceiveDataConfig {
    pub listener: Option<TcpListener>,
    pub quic_bind_addr: Option<IpAddr>,
}

/// Run one receive session with an optional pre-bound TCP listener and
/// optional QUIC bind address. Used by `qsync receive`; the control protocol
/// and data path stay identical to the one-shot `qsync server --stdio`
/// receiver.
pub(crate) fn run_receive_session<R, W>(
    args: &ServerArgs,
    input: R,
    output: &mut W,
    cancel: Arc<AtomicBool>,
    data: ReceiveDataConfig,
    overrides: &ReceiveOverrides,
    received_any: Arc<AtomicBool>,
) -> Result<()>
where
    R: Read + Send + 'static,
    W: Write,
{
    let ReceiveDataConfig {
        listener,
        quic_bind_addr,
    } = data;
    let token = random_token()?;
    let want_quic = matches!(
        args.transport,
        ServerTransport::Quic | ServerTransport::Both
    );
    let quic = if want_quic {
        let udp_buffer = qsync_core::resource::quic_udp_buffer_per_connection(
            args.quic_udp_buffer,
            args.quic_connections,
        );
        match QuicServer::bind_on(
            quic_bind_addr,
            args.port_range.as_deref(),
            args.idle_timeout,
            args.quic_connections,
            udp_buffer,
        ) {
            Ok(server) => Some(server),
            Err(err) if matches!(args.transport, ServerTransport::Both) => {
                tracing::warn!(error = %err, "QUIC setup failed; serving TCP only");
                None
            }
            Err(err) => {
                send_error(output, &err);
                return Err(err);
            }
        }
    } else {
        None
    };
    if listener.is_none() && quic.is_none() {
        let err = QsyncError::Internal("no data transport available".into());
        send_error(output, &err);
        return Err(err);
    }

    let mut guard = TransportGuard {
        quic: quic.as_ref(),
        probe: None,
    };
    let tcp_port = match &listener {
        Some(listener) => Some(
            listener
                .local_addr()
                .map_err(|err| QsyncError::Ssh(format!("get receive listener address: {err}")))?
                .port(),
        ),
        None => None,
    };
    let quic_info = quic.as_ref().map(|server| QuicInfo {
        ports: server.ports(),
        cert_hash: server.cert_hash_hex(),
        connections: server.connections() as u8,
    });
    let control = ControlReader::spawn_with_received(input, Arc::clone(&cancel), received_any)?;
    write_message(
        output,
        &ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            token: hex::encode(token),
            tcp_port,
            quic: quic_info,
        },
    )
    .map_err(control_io)?;
    if let Some(port) = tcp_port {
        tracing::debug!(port, "sent receive ready");
    } else if let Some(server) = quic.as_ref() {
        tracing::debug!(quic_ports = ?server.ports(), "sent receive ready");
    }

    if matches!(args.transport, ServerTransport::Both) {
        if let Some(server) = quic.as_ref() {
            match ProbeAccept::spawn(server, Arc::clone(&cancel)) {
                Ok(probe) => guard.probe = Some(probe),
                Err(err) => {
                    send_error(output, &err);
                    return Err(err);
                }
            }
        }
    }

    serve_after_ready_with_overrides(
        &control,
        output,
        token,
        ServeSession {
            args,
            listener,
            quic: quic.as_ref(),
            accept_rx: guard.probe.as_ref().map(ProbeAccept::receiver),
            overrides: Some(overrides),
        },
    )
}

struct ServeSession<'a> {
    args: &'a ServerArgs,
    listener: Option<TcpListener>,
    quic: Option<&'a QuicServer>,
    accept_rx: Option<&'a MpscReceiver<Result<QuicShard>>>,
    overrides: Option<&'a ReceiveOverrides>,
}

/// Handle one transfer after the server has sent `Ready`. Shared by the
/// one-shot stdio server and the persistent server.
pub(crate) fn serve_after_ready<W: Write>(
    args: &ServerArgs,
    control: &ControlReader,
    output: &mut W,
    token: [u8; TOKEN_BYTES],
    listener: Option<TcpListener>,
    quic: Option<&QuicServer>,
    accept_rx: Option<&MpscReceiver<Result<QuicShard>>>,
) -> Result<()> {
    serve_after_ready_with_overrides(
        control,
        output,
        token,
        ServeSession {
            args,
            listener,
            quic,
            accept_rx,
            overrides: None,
        },
    )
}

fn serve_after_ready_with_overrides<W: Write>(
    control: &ControlReader,
    output: &mut W,
    token: [u8; TOKEN_BYTES],
    session: ServeSession<'_>,
) -> Result<()> {
    let ServeSession {
        args,
        listener,
        quic,
        accept_rx,
        overrides,
    } = session;
    let file_info = control.recv_or_error(Duration::from_secs(30), output)?;
    if overrides.is_some() {
        if let ControlMessage::Error { code, message } = &file_info {
            return Err(QsyncError::from_code(*code, message.clone()));
        }
    }
    let ControlMessage::FileInfo {
        transport,
        dest_path,
        overwrite,
        file_size,
        chunk_size,
        parallel,
        source,
        ..
    } = file_info
    else {
        let err = QsyncError::Protocol("expected file_info".into());
        send_error(output, &err);
        return Err(err);
    };
    let transport = match transport {
        Transport::Tcp if listener.is_none() => {
            let err = QsyncError::Protocol("tcp transport was not offered by this server".into());
            send_error(output, &err);
            return Err(err);
        }
        Transport::Quic if quic.is_none() => {
            let err = QsyncError::Protocol("quic transport was not offered by this server".into());
            send_error(output, &err);
            return Err(err);
        }
        other => other,
    };
    let dest_path = match overrides {
        Some(overrides) => overrides.dest_path.clone(),
        None => PathBuf::from(dest_path),
    };
    let overwrite = overrides.map(|o| o.overwrite).unwrap_or(overwrite);
    let parallel = parallel as usize;
    let write_mode = receiver_write_mode(args.write_mode);
    let extra = match write_mode {
        ReceiverWriteMode::Direct => qsync_core::resource::direct_io_overhead(parallel),
        ReceiverWriteMode::Buffered => 0,
    };
    if extra > 0 {
        if let Err(err) =
            qsync_core::resource::MemoryBudget::detect_with_extra(None, parallel, extra)
        {
            send_error(output, &err);
            return Err(err);
        }
    }
    tracing::debug!(
        dest = %dest_path.display(),
        file_size,
        chunk_size,
        parallel,
        ?transport,
        write_mode = %args.write_mode.as_str(),
        "received file_info"
    );

    let receiver = match Receiver::prepare(ReceiverOptions {
        dest_path,
        requested_chunk_size: chunk_size,
        file_size,
        source,
        overwrite,
        parallel,
        write_mode,
        checkpoint_bytes: args.checkpoint_bytes,
        checkpoint_interval: args.checkpoint_interval,
        accept_timeout: Duration::from_secs(60),
        idle_timeout: args.idle_timeout,
        token,
    }) {
        Ok(receiver) => receiver,
        Err(err) => {
            send_error(output, &err);
            return Err(err);
        }
    };

    let config = receiver.config();
    tracing::debug!(
        transfer_id = %hex::encode(config.transfer_id),
        chunk_size = config.chunk_size,
        completed_chunks = config.completed_chunks(),
        "prepared receiver"
    );
    write_message(
        output,
        &ControlMessage::Config {
            transfer_id: hex::encode(config.transfer_id),
            chunk_size: config.chunk_size,
            resume_bitmap: config.bitmap_hex(),
            completed_chunks: config.completed_chunks(),
        },
    )
    .map_err(control_io)?;

    if transport == Transport::Tcp {
        if let Some(quic) = quic {
            quic.close();
        }
    }

    tracing::debug!(?transport, "starting data phase");
    let mut session = None;
    let run_stats = match transport {
        Transport::Tcp => {
            let listener =
                listener.ok_or_else(|| QsyncError::Internal("tcp listener missing".into()))?;
            receiver.run_with_cancel(listener, control.cancel())
        }
        Transport::Quic => {
            drop(listener);
            if receiver.is_complete() {
                // The client skips the data plane when the bitmap is complete.
                if let Some(quic) = quic {
                    quic.close();
                }
                receiver.run_streams_with_cancel(Vec::new(), control.cancel())
            } else {
                let cancel = control.cancel();
                match accept_quic_session(quic, accept_rx, args.quic_connections, parallel, &cancel)
                {
                    Ok((accepted, streams)) => {
                        session = Some(accepted);
                        receiver.run_streams_with_cancel(streams, cancel)
                    }
                    Err(err) => Err(err),
                }
            }
        }
    };
    let run_stats = match run_stats {
        Ok(stats) => stats,
        Err(err) => {
            send_error(output, &err);
            return Err(err);
        }
    };
    tracing::debug!(
        bytes = run_stats.bytes_received,
        chunks = run_stats.completed_chunks,
        "data phase complete"
    );

    let finish_message = control.recv_or_error(Duration::from_secs(60), output)?;
    if !matches!(finish_message, ControlMessage::Finish) {
        let err = QsyncError::Protocol("expected finish".into());
        send_error(output, &err);
        return Err(err);
    }

    let finish_stats = match receiver.finish() {
        Ok(stats) => stats,
        Err(err) => {
            send_error(output, &err);
            return Err(err);
        }
    };

    let elapsed_ms = (finish_stats.elapsed + finish_stats.sync_elapsed)
        .as_millis()
        .min(u64::MAX as u128) as u64;
    write_message(
        output,
        &ControlMessage::Result {
            status: ResultStatus::Ok,
            bytes_sent: finish_stats.bytes_received,
            elapsed_ms,
        },
    )
    .map_err(control_io)?;
    output
        .flush()
        .map_err(|err| QsyncError::Ssh(format!("flush control channel: {err}")))?;

    let requested_write_mode = args.write_mode.as_str();
    let effective_write_mode = receiver_write_mode_name(finish_stats.write_mode);
    tracing::info!(
        dest = %receiver.dest_path().display(),
        chunks = finish_stats.completed_chunks,
        bytes = finish_stats.bytes_received,
        chunks_received = run_stats.completed_chunks,
        requested_write_mode = %requested_write_mode,
        effective_write_mode = %effective_write_mode,
        "transfer complete"
    );
    if matches!(args.write_mode, WriteMode::Direct)
        && finish_stats.write_mode == ReceiverWriteMode::Buffered
    {
        tracing::warn!(
            "receiver requested --write-mode direct but used buffered I/O; the filesystem may not support O_DIRECT or the transfer did not need multi-worker direct writes"
        );
    }
    drop(session);
    Ok(())
}

/// Accept all N QUIC connections and their streams. In `both` mode the first
/// shard was already accepted by the probe thread; the remaining shards are
/// accepted here after `config`.
fn accept_quic_session(
    quic: Option<&QuicServer>,
    probe: Option<&MpscReceiver<Result<QuicShard>>>,
    connections: usize,
    parallel: usize,
    cancel: &AtomicBool,
) -> Result<(QuicSession, Vec<DataStream>)> {
    let mut shards = Vec::with_capacity(connections);
    if let Some(probe) = probe {
        let deadline = Instant::now() + Duration::from_secs(60);
        let shard = loop {
            if cancel.load(Ordering::Relaxed) {
                return Err(QsyncError::DataConnection("transfer cancelled".into()));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(QsyncError::DataConnection(
                    "timed out waiting for QUIC connection".into(),
                ));
            }
            match probe.recv_timeout(remaining.min(Duration::from_millis(100))) {
                Ok(Ok(shard)) => break shard,
                Ok(Err(err)) => return Err(err),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => {
                    return Err(QsyncError::DataConnection(
                        "QUIC accept thread exited".into(),
                    ));
                }
            }
        };
        shards.push(shard);
    }
    if shards.len() > connections {
        return Err(QsyncError::Internal(
            "received more QUIC probe connections than configured".into(),
        ));
    }
    let server = quic.ok_or_else(|| QsyncError::Internal("quic server missing".into()))?;
    for index in shards.len()..connections {
        shards.push(server.accept_shard(index, cancel, Duration::from_secs(60))?);
    }
    let session = QuicSession::from_shards(shards);
    let streams = session.accept_streams(parallel, cancel, Duration::from_secs(60))?;
    Ok((session, streams))
}

/// Background accept of the first QUIC shard in `both` mode. The owning
/// session must join it before it exits so no clone of the QUIC endpoint can
/// outlive the session and hold UDP ports for the next `attach`.
struct ProbeAccept {
    cancel: Arc<AtomicBool>,
    rx: MpscReceiver<Result<QuicShard>>,
    handle: Option<thread::JoinHandle<()>>,
}

impl ProbeAccept {
    fn spawn(server: &QuicServer, cancel: Arc<AtomicBool>) -> Result<Self> {
        let thread_cancel = Arc::clone(&cancel);
        let server = server.clone();
        let (tx, rx) = mpsc::channel();
        let handle = thread::Builder::new()
            .name("qsync-quic-accept".into())
            .spawn(move || {
                let accepted = server.accept_shard(0, &thread_cancel, Duration::from_secs(60));
                let _ = tx.send(accepted);
            })
            .map_err(|err| QsyncError::Internal(format!("spawn QUIC accept thread: {err}")))?;
        Ok(Self {
            cancel,
            rx,
            handle: Some(handle),
        })
    }

    fn receiver(&self) -> &MpscReceiver<Result<QuicShard>> {
        &self.rx
    }

    fn finish(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        if let Some(handle) = self.handle.take() {
            if handle.join().is_err() {
                tracing::error!("QUIC accept thread panicked");
            }
        }
    }
}

impl Drop for ProbeAccept {
    fn drop(&mut self) {
        self.finish();
    }
}

/// Closes QUIC endpoints and joins the probe accept thread on every exit path.
struct TransportGuard<'a> {
    quic: Option<&'a QuicServer>,
    probe: Option<ProbeAccept>,
}

impl Drop for TransportGuard<'_> {
    fn drop(&mut self) {
        if let Some(quic) = self.quic {
            quic.close();
        }
        if let Some(mut probe) = self.probe.take() {
            probe.finish();
        }
    }
}

pub(crate) struct ControlReader {
    rx: MpscReceiver<Result<ControlMessage>>,
    cancel: Arc<AtomicBool>,
}

impl ControlReader {
    pub(crate) fn spawn<R>(input: R, cancel: Arc<AtomicBool>) -> Result<Self>
    where
        R: Read + Send + 'static,
    {
        let received_any = Arc::new(AtomicBool::new(false));
        Self::spawn_inner(input, cancel, received_any)
    }

    fn spawn_with_received<R>(
        input: R,
        cancel: Arc<AtomicBool>,
        received_any: Arc<AtomicBool>,
    ) -> Result<Self>
    where
        R: Read + Send + 'static,
    {
        Self::spawn_inner(input, cancel, received_any)
    }

    fn spawn_inner<R>(
        input: R,
        cancel: Arc<AtomicBool>,
        received_any: Arc<AtomicBool>,
    ) -> Result<Self>
    where
        R: Read + Send + 'static,
    {
        let (tx, rx) = mpsc::channel();
        let thread_cancel = Arc::clone(&cancel);
        thread::Builder::new()
            .name("qsync-control".into())
            .spawn(move || {
                let mut input = BufReader::new(input);
                loop {
                    match read_message(&mut input) {
                        Ok(Some(message)) => {
                            received_any.store(true, Ordering::SeqCst);
                            if tx.send(Ok(message)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            thread_cancel.store(true, Ordering::SeqCst);
                            let _ = tx.send(Err(QsyncError::DataConnection(
                                "control channel closed".into(),
                            )));
                            break;
                        }
                        Err(err) => {
                            thread_cancel.store(true, Ordering::SeqCst);
                            let _ = tx.send(Err(control_io(err)));
                            break;
                        }
                    }
                }
            })
            .map_err(|err| QsyncError::Ssh(format!("spawn control reader: {err}")))?;
        Ok(Self { rx, cancel })
    }

    fn cancel(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    fn recv(&self, timeout: Duration) -> Result<ControlMessage> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(message)) => Ok(message),
            Ok(Err(err)) => Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(QsyncError::DataConnection(
                "timed out waiting for control message".into(),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(QsyncError::DataConnection(
                "control channel disconnected".into(),
            )),
        }
    }

    fn recv_or_error(&self, timeout: Duration, output: &mut impl Write) -> Result<ControlMessage> {
        match self.recv(timeout) {
            Ok(message) => Ok(message),
            Err(err) => {
                send_error(output, &err);
                Err(err)
            }
        }
    }
}

pub(crate) fn control_io(err: QsyncError) -> QsyncError {
    match err {
        QsyncError::Io(err) => QsyncError::DataConnection(format!("control channel: {err}")),
        other => other,
    }
}

pub(crate) fn send_error(output: &mut impl Write, err: &QsyncError) {
    let message = ControlMessage::Error {
        code: err.code().as_u32(),
        message: err.to_string(),
    };
    let _ = write_message(output, &message);
    let _ = output.flush();
}

pub(crate) fn bind_listener(port_range: Option<&str>) -> Result<TcpListener> {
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
        match bind_dual_stack(port) {
            Ok(listener) => return Ok(listener),
            Err(err) if is_ipv6_unavailable(&err) => {
                ipv6_unavailable = true;
                break;
            }
            Err(err) => last_error = Some(err),
        }
    }
    if ipv6_unavailable {
        tracing::debug!("IPv6 unavailable, listening on IPv4 only");
        for &port in &ports {
            match bind_ipv4(port) {
                Ok(listener) => return Ok(listener),
                Err(err) => last_error = Some(err),
            }
        }
    }

    let detail = last_error
        .map(|err| err.to_string())
        .unwrap_or_else(|| "empty range".into());
    match port_range {
        Some(range) => Err(QsyncError::Ssh(format!(
            "no free port in range {range}: {detail}"
        ))),
        None => Err(QsyncError::Ssh(format!("bind data listener: {detail}"))),
    }
}

/// Bind an IPv6 wildcard socket with `IPV6_V6ONLY` cleared, so one listener
/// accepts both IPv4 and IPv6 data connections. `SO_REUSEADDR` lets the
/// persistent server reuse a port range immediately after a session closes.
fn bind_dual_stack(port: u16) -> io::Result<TcpListener> {
    // SAFETY: the socket is owned by this function until `from_raw_fd`
    // succeeds; every early return closes it. `sockaddr_in6` and the
    // `setsockopt` value pointers are valid for their stated lengths.
    unsafe {
        let fd = libc::socket(libc::AF_INET6, libc::SOCK_STREAM, libc::IPPROTO_TCP);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let one: libc::c_int = 1;
        if libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            &one as *const libc::c_int as *const libc::c_void,
            mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) < 0
        {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        let v6only: libc::c_int = 0;
        if libc::setsockopt(
            fd,
            libc::IPPROTO_IPV6,
            libc::IPV6_V6ONLY,
            &v6only as *const libc::c_int as *const libc::c_void,
            mem::size_of::<libc::c_int>() as libc::socklen_t,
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
            mem::size_of::<libc::sockaddr_in6>() as libc::socklen_t,
        ) < 0
        {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        if libc::listen(fd, 128) < 0 {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        Ok(TcpListener::from_raw_fd(fd))
    }
}

fn bind_ipv4(port: u16) -> io::Result<TcpListener> {
    // SAFETY: the socket is owned by this function until `from_raw_fd`
    // succeeds; every early return closes it. `sockaddr_in` and the
    // `setsockopt` value pointer are valid for their stated lengths.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, libc::IPPROTO_TCP);
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        let one: libc::c_int = 1;
        if libc::setsockopt(
            fd,
            libc::SOL_SOCKET,
            libc::SO_REUSEADDR,
            &one as *const libc::c_int as *const libc::c_void,
            mem::size_of::<libc::c_int>() as libc::socklen_t,
        ) < 0
        {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        let addr = libc::sockaddr_in {
            sin_family: libc::AF_INET as libc::sa_family_t,
            sin_port: port.to_be(),
            sin_addr: libc::in_addr { s_addr: 0 },
            sin_zero: [0; 8],
        };
        if libc::bind(
            fd,
            &addr as *const libc::sockaddr_in as *const libc::sockaddr,
            mem::size_of::<libc::sockaddr_in>() as libc::socklen_t,
        ) < 0
        {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        if libc::listen(fd, 128) < 0 {
            let err = io::Error::last_os_error();
            libc::close(fd);
            return Err(err);
        }
        Ok(TcpListener::from_raw_fd(fd))
    }
}

fn is_ipv6_unavailable(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EAFNOSUPPORT) | Some(libc::EPROTONOSUPPORT) | Some(libc::EADDRNOTAVAIL)
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, TcpStream};

    #[test]
    fn parses_port_ranges() {
        assert_eq!(parse_port_range("41000-41010").unwrap(), (41000, 41010));
        assert_eq!(parse_port_range("41000-41000").unwrap(), (41000, 41000));
        assert!(parse_port_range("41010-41000").is_err());
        assert!(parse_port_range("0-10").is_err());
        assert!(parse_port_range("41000").is_err());
        assert!(parse_port_range("a-b").is_err());
    }

    #[test]
    fn dual_stack_listener_accepts_ipv4() {
        let listener = match bind_dual_stack(0) {
            Ok(listener) => listener,
            Err(_) => return,
        };
        let addr = listener.local_addr().unwrap();
        assert!(addr.is_ipv6(), "{addr}");
        let client = TcpStream::connect((Ipv4Addr::LOCALHOST, addr.port())).unwrap();
        let (server, _) = listener.accept().unwrap();
        drop((client, server));
    }

    #[test]
    fn receive_listener_binds_requested_address() {
        let listener = bind_receive_listener(Some(IpAddr::V4(Ipv4Addr::LOCALHOST)), None).unwrap();
        let addr = listener.local_addr().unwrap();
        assert_eq!(addr.ip(), std::net::IpAddr::V4(Ipv4Addr::LOCALHOST));
        assert_ne!(addr.port(), 0);
    }
}
