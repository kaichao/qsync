use std::fs;
use std::io::IsTerminal;
use std::net::{Ipv4Addr, SocketAddr, TcpStream, ToSocketAddrs};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use qsync_core::checkpoint::{Bitmap, SourceIdentity};
use qsync_core::config::{
    CHUNK_SIZE_ALIGNMENT, DEFAULT_CHUNK_SIZE, DEFAULT_QUIC_CHUNK_SIZE, DEFAULT_QUIC_CONNECTIONS,
    DEFAULT_QUIC_INFLIGHT_CHUNKS, MAX_CHUNK_SIZE, MAX_INFLIGHT_CHUNKS_PER_WORKER, MAX_PARALLEL,
    MIN_CHUNK_SIZE, MIN_PARALLEL,
};
use qsync_core::protocol::control::{
    ControlMessage, PROTOCOL_VERSION, QuicInfo, TOKEN_BYTES, TRANSFER_ID_BYTES, Transport,
};
use qsync_core::resource::{MemoryBudget, quic_udp_buffer_per_connection};
use qsync_core::transfer::DataStream;
use qsync_core::transfer::sender::{Progress, SenderOptions, SenderStats, send, send_streams};
use qsync_core::{QsyncError, Result};

use crate::cli::{
    DataPath, ReceiveDataPath, SendArgs, SenderStdioArgs, ServerTransport, WriteMode, parse_size,
};
use crate::quic;
use crate::session::{ControlChannel, ControlTransport, StdioControlChannel};
use crate::socks::{Socks5Auth, Socks5Proxy};
use crate::ssh::{
    RemoteServerOptions, RemoteSpec, SshTunnel, parse_destination, remote_attach_command,
    remote_command,
};

const READY_TIMEOUT: Duration = Duration::from_secs(10);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(60);
const RESULT_TIMEOUT: Duration = Duration::from_secs(3600);
/// Minimum QUIC handshake RTT that selects QUIC in `auto` mode. Low-RTT
/// paths stay on TCP; see docs/quic-data-plane.md §3.3.
const AUTO_QUIC_RTT_THRESHOLD: Duration = Duration::from_millis(10);
/// Startup attempts for `ssh -N -L`; a second attempt retries the tiny race
/// where another process grabs the local tunnel port first.
const TUNNEL_START_ATTEMPTS: usize = 2;
const TUNNEL_CONNECT_RETRY: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocol {
    Tcp,
    Quic,
    Auto,
}

#[derive(Debug, Clone, Copy)]
struct AutoSelectOptions {
    connect_timeout: Duration,
    idle_timeout: Duration,
    quic_udp_buffer: u64,
}

struct ReadyInfo {
    tcp_port: Option<u16>,
    quic: Option<QuicInfo>,
    token: [u8; TOKEN_BYTES],
}

struct SenderPlan {
    transfer_id: [u8; TRANSFER_ID_BYTES],
    chunk_size: u32,
    resume_bitmap: Bitmap,
    inflight: usize,
}

fn wait_ready(channel: &mut impl ControlTransport) -> Result<ReadyInfo> {
    let ready = channel.recv(READY_TIMEOUT).map_err(|err| match err {
        QsyncError::DataConnection(message) => QsyncError::Ssh(message),
        other => other,
    })?;
    let (tcp_port, quic, token) = match ready {
        ControlMessage::Ready {
            protocol,
            token,
            tcp_port,
            quic,
        } => {
            if protocol != PROTOCOL_VERSION {
                return Err(QsyncError::Incompatible(format!(
                    "server control protocol {protocol}"
                )));
            }
            (tcp_port, quic, token)
        }
        ControlMessage::Error { code, message } => {
            return Err(QsyncError::from_code(code, message));
        }
        other => return Err(unexpected("ready", &other)),
    };
    let token = decode_fixed::<TOKEN_BYTES>(&token, "ready.token")?;
    Ok(ReadyInfo {
        tcp_port,
        quic,
        token,
    })
}

struct SenderHandshakeInput<'a> {
    transport: Transport,
    dest_path: &'a str,
    overwrite: bool,
    file_size: u64,
    source: SourceIdentity,
    parallel: usize,
    chunk_size: Option<u32>,
    inflight: Option<usize>,
}

fn sender_handshake(
    channel: &mut impl ControlTransport,
    input: SenderHandshakeInput<'_>,
) -> Result<Option<SenderPlan>> {
    let (chunk_size, inflight) =
        effective_transfer_knobs(input.chunk_size, input.inflight, input.transport);
    channel.send(&ControlMessage::FileInfo {
        protocol: PROTOCOL_VERSION,
        transport: input.transport,
        dest_path: input.dest_path.to_string(),
        overwrite: input.overwrite,
        file_size: input.file_size,
        chunk_size,
        parallel: input.parallel as u8,
        source: input.source,
    })?;
    let config_message = channel.recv(CONFIG_TIMEOUT)?;
    if let ControlMessage::Error { code, message } = &config_message {
        return Err(QsyncError::from_code(*code, message.clone()));
    }
    let ControlMessage::Config {
        transfer_id,
        chunk_size,
        ..
    } = &config_message
    else {
        return Err(unexpected("config", &config_message));
    };
    let transfer_id = decode_fixed::<TRANSFER_ID_BYTES>(transfer_id, "config.transfer_id")?;
    let resume_bitmap = config_message
        .resume_bitmap(input.file_size)?
        .ok_or_else(|| QsyncError::Protocol("config message has no resume bitmap".into()))?;
    let chunk_size = *chunk_size;
    if resume_bitmap.is_complete() {
        channel.send(&ControlMessage::Finish)?;
        finish_result(channel)?;
        return Ok(None);
    }
    Ok(Some(SenderPlan {
        transfer_id,
        chunk_size,
        resume_bitmap,
        inflight,
    }))
}

pub fn run(args: SendArgs) -> Result<()> {
    let protocol = validate_args(&args)?;
    if args.server_socket.is_none() {
        crate::cli::warn_bw_limit_idle(args.bw_limit, args.idle_timeout);
    }
    let socks5 = parse_socks5_config(&args)?;
    let persistent = args.server_socket.is_some();
    let auto_bbr = protocol == Protocol::Auto && args.data_path != DataPath::Ssh && bbr_available();
    let launch_transport = if persistent {
        None
    } else {
        let transport = server_transport_for(protocol, auto_bbr, args.data_path);
        validate_quic_options(&args, transport)?;
        validate_memory(&args, transport, args.quic_connections)?;
        Some(transport)
    };
    let remote = parse_destination(&args.destination)?;

    let metadata = fs::metadata(&args.source).map_err(|err| {
        QsyncError::Target(format!("stat source {}: {err}", args.source.display()))
    })?;
    if !metadata.is_file() {
        return Err(QsyncError::Target(format!(
            "source {} is not a regular file",
            args.source.display()
        )));
    }
    let file_size = metadata.len();
    let source = SourceIdentity::from_metadata(&metadata)?;

    let command = match &args.server_socket {
        Some(socket) => remote_attach_command(&args.remote_bin, socket),
        None => {
            let transport = launch_transport.ok_or_else(|| {
                QsyncError::Internal("non-persistent send is missing a launch transport".into())
            })?;
            remote_command(RemoteServerOptions {
                remote_bin: &args.remote_bin,
                transport,
                port_range: args.port_range.as_deref(),
                quic_connections: args.quic_connections,
                quic_udp_buffer: args.quic_udp_buffer,
                tcp_socket_buffer: args.tcp_socket_buffer,
                write_mode: args.write_mode,
                verbose: args.verbose,
                checkpoint_bytes: args.checkpoint_bytes,
                checkpoint_interval: args.checkpoint_interval,
                idle_timeout: args.idle_timeout,
            })
        }
    };
    let mut channel = ControlChannel::spawn(&args.ssh, &remote.ssh_target, &command)?;

    let ready = wait_ready(&mut channel)?;
    let tcp_port = ready.tcp_port;
    let quic = ready.quic;
    let token = ready.token;
    if !persistent {
        if let Some(info) = &quic {
            if info.connections as usize != args.quic_connections {
                return Err(QsyncError::Protocol(format!(
                    "server offered {} QUIC connections but --quic-connections is {}",
                    info.connections, args.quic_connections
                )));
            }
        }
    }
    let mut probed = None;
    let transport = if persistent {
        select_persistent_transport(
            &remote.connect_host,
            &args,
            protocol,
            auto_bbr,
            tcp_port,
            quic.as_ref(),
            &mut probed,
        )?
    } else if matches!(args.data_path, DataPath::Ssh | DataPath::Socks5) {
        if tcp_port.is_none() {
            return Err(QsyncError::Protocol(
                "server did not offer tcp transport".into(),
            ));
        }
        Transport::Tcp
    } else {
        match protocol {
            Protocol::Tcp => {
                if tcp_port.is_none() {
                    return Err(QsyncError::Protocol(
                        "server did not offer tcp transport".into(),
                    ));
                }
                Transport::Tcp
            }
            Protocol::Quic => {
                if quic.is_none() {
                    return Err(QsyncError::Protocol(
                        "server did not offer quic transport".into(),
                    ));
                }
                Transport::Quic
            }
            Protocol::Auto => auto_select(
                &remote.connect_host,
                &args,
                tcp_port,
                quic.as_ref(),
                &mut probed,
            )?,
        }
    };
    tracing::info!(
        ?protocol,
        ?launch_transport,
        auto_bbr,
        ?transport,
        data_path = ?args.data_path,
        "data transport selected"
    );
    let Some(plan) = sender_handshake(
        &mut channel,
        SenderHandshakeInput {
            transport,
            dest_path: &remote.path,
            overwrite: args.overwrite,
            file_size,
            source,
            parallel: args.parallel,
            chunk_size: args.chunk_size,
            inflight: args.inflight_chunks,
        },
    )?
    else {
        if args.blake3 {
            let hash = qsync_core::summary::hash_file(&args.source)?;
            println!("{hash}  {}", args.source.display());
        }
        return Ok(());
    };
    let chunk_size = plan.chunk_size;
    let inflight = plan.inflight;
    let bitmap = plan.resume_bitmap;
    let transfer_id = plan.transfer_id;

    let progress = Arc::new(Progress::default());
    let resumed_bytes = completed_bytes(&bitmap, chunk_size, file_size);
    let (stop_tx, progress_thread) =
        spawn_progress(Arc::clone(&progress), file_size, resumed_bytes);

    let options = SenderOptions {
        source: args.source.clone(),
        expected_source: source,
        chunk_size,
        parallel: args.parallel,
        inflight,
        resume_bitmap: bitmap,
        transfer_id,
        token,
        progress: Some(Arc::clone(&progress)),
        blake3: args.blake3,
        bw_limit: args.bw_limit,
    };
    let mut session = probed;
    let mut tunnel = None;
    let send_result = match transport {
        Transport::Tcp => match tcp_port {
            Some(port) => match connect_tcp_for_path(
                &args,
                &remote,
                port,
                auto_bbr,
                socks5.as_ref(),
                &mut tunnel,
            ) {
                Ok(streams) => send(options, streams),
                Err(err) => Err(err),
            },
            None => Err(QsyncError::Protocol(
                "server did not offer a tcp port".into(),
            )),
        },
        Transport::Quic => send_quic(&args, &remote, quic.as_ref(), &mut session, options),
    };
    let _ = stop_tx.send(());
    let _ = progress_thread.join();
    let stats = match send_result {
        Ok(stats) => stats,
        Err(err) => {
            return Err(if tunnel.is_some() {
                annotate_tunnel_error(err)
            } else {
                err
            });
        }
    };

    channel.send(&ControlMessage::Finish)?;
    finish_result(&mut channel)?;
    drop(session);
    drop(tunnel);
    if let Some(hash) = stats.blake3 {
        println!("{hash}  {}", args.source.display());
    }
    eprintln!(
        "qsync: sent {} bytes in {:.3}s ({:.1} MiB/s), {} chunks, {} resumed",
        stats.bytes_sent,
        stats.elapsed.as_secs_f64(),
        throughput_mib_s(stats.bytes_sent, stats.elapsed),
        stats.total_chunks,
        stats.resumed_chunks,
    );
    Ok(())
}

/// Hidden remote sender side for `qsync receive`: control messages use
/// stdin/stdout, data connections use either the SSH reverse-forwarded
/// loopback port, a direct connection back to the receiver, or auto fallback.
pub fn run_sender_stdio(args: SenderStdioArgs) -> Result<()> {
    if !args.stdio {
        return Err(QsyncError::Config("qsync sender requires --stdio".into()));
    }
    validate_sender_stdio_args(&args)?;
    let protocol = parse_protocol(&args.protocol)?;
    let tunnel_addrs = args
        .connect
        .iter()
        .map(|value| parse_connect_addr(value))
        .collect::<Result<Vec<_>>>()?;
    if args.data_path == ReceiveDataPath::Ssh && tunnel_addrs.is_empty() {
        return Err(QsyncError::Config(
            "--connect is required with --data-path ssh".into(),
        ));
    }
    let direct_host = if args.data_path != ReceiveDataPath::Ssh {
        resolve_direct_host(args.data_host.as_deref())?
    } else {
        None
    };
    if args.data_path == ReceiveDataPath::Direct && direct_host.is_none() {
        return Err(QsyncError::Config(
            "direct receive requires --data-host or SSH_CONNECTION to determine the receiver address"
                .into(),
        ));
    }
    if args.data_path == ReceiveDataPath::Auto && direct_host.is_none() && tunnel_addrs.is_empty() {
        return Err(QsyncError::Config(
            "auto receive has neither a direct receiver address nor an SSH reverse tunnel endpoint"
                .into(),
        ));
    }
    let auto_bbr =
        protocol == Protocol::Auto && args.data_path != ReceiveDataPath::Ssh && bbr_available();

    let mut channel = StdioControlChannel::spawn()?;
    let ready = wait_ready(&mut channel)?;
    let tcp_port = ready.tcp_port;
    let mut probed = None;
    let transport = match args.data_path {
        ReceiveDataPath::Ssh => {
            if tcp_port.is_none() {
                return Err(QsyncError::Protocol(
                    "server did not offer tcp transport".into(),
                ));
            }
            if ready.quic.is_some() {
                return Err(QsyncError::Protocol(
                    "receive server unexpectedly offered quic transport".into(),
                ));
            }
            Transport::Tcp
        }
        ReceiveDataPath::Direct | ReceiveDataPath::Auto => match protocol {
            Protocol::Tcp => {
                if tcp_port.is_none() {
                    return Err(QsyncError::Protocol(
                        "server did not offer tcp transport".into(),
                    ));
                }
                Transport::Tcp
            }
            Protocol::Quic => {
                if ready.quic.is_none() {
                    return Err(QsyncError::Protocol(
                        "server did not offer quic transport".into(),
                    ));
                }
                Transport::Quic
            }
            Protocol::Auto if auto_bbr => {
                if tcp_port.is_none() {
                    return Err(QsyncError::Protocol(
                        "server did not offer tcp transport".into(),
                    ));
                }
                Transport::Tcp
            }
            Protocol::Auto => match direct_host.as_deref() {
                Some(host) => auto_select_with_options(
                    host,
                    AutoSelectOptions {
                        connect_timeout: args.connect_timeout,
                        idle_timeout: args.idle_timeout,
                        quic_udp_buffer: args.quic_udp_buffer,
                    },
                    tcp_port,
                    ready.quic.as_ref(),
                    &mut probed,
                )?,
                None => {
                    tracing::warn!("direct receive address unavailable; using SSH reverse tunnel");
                    if tcp_port.is_none() {
                        return Err(QsyncError::Protocol(
                            "server did not offer tcp transport".into(),
                        ));
                    }
                    Transport::Tcp
                }
            },
        },
    };
    if protocol == Protocol::Quic && ready.quic.is_none() {
        return Err(QsyncError::Protocol(
            "server did not offer quic transport".into(),
        ));
    }
    let memory_result = match transport {
        Transport::Tcp => validate_memory_settings(
            &args.memory_limit,
            args.parallel,
            ServerTransport::Tcp,
            1,
            args.quic_udp_buffer,
        ),
        Transport::Quic => {
            let connections = ready
                .quic
                .as_ref()
                .map(|info| info.connections as usize)
                .unwrap_or(args.quic_connections);
            validate_memory_settings(
                &args.memory_limit,
                args.parallel,
                ServerTransport::Quic,
                connections,
                args.quic_udp_buffer,
            )
        }
    };
    if let Err(err) = memory_result {
        send_control_error(&mut channel, &err);
        return Err(err);
    }

    let metadata = match fs::metadata(&args.source) {
        Ok(metadata) => metadata,
        Err(err) => {
            let err = QsyncError::Target(format!("stat source {}: {err}", args.source.display()));
            send_control_error(&mut channel, &err);
            return Err(err);
        }
    };
    if !metadata.is_file() {
        let err = QsyncError::Target(format!(
            "source {} is not a regular file",
            args.source.display()
        ));
        send_control_error(&mut channel, &err);
        return Err(err);
    }
    let file_size = metadata.len();
    let source = match SourceIdentity::from_metadata(&metadata) {
        Ok(source) => source,
        Err(err) => {
            send_control_error(&mut channel, &err);
            return Err(err);
        }
    };
    let Some(plan) = sender_handshake(
        &mut channel,
        SenderHandshakeInput {
            transport,
            dest_path: "qsync-receive",
            overwrite: false,
            file_size,
            source,
            parallel: args.parallel,
            chunk_size: args.chunk_size,
            inflight: args.inflight_chunks,
        },
    )?
    else {
        channel.finish()?;
        return Ok(());
    };

    let progress = Arc::new(Progress::default());
    let resumed_bytes = completed_bytes(&plan.resume_bitmap, plan.chunk_size, file_size);
    let (stop_tx, progress_thread) =
        spawn_progress(Arc::clone(&progress), file_size, resumed_bytes);
    let options = SenderOptions {
        source: args.source.clone(),
        expected_source: source,
        chunk_size: plan.chunk_size,
        parallel: args.parallel,
        inflight: plan.inflight,
        resume_bitmap: plan.resume_bitmap,
        transfer_id: plan.transfer_id,
        token: ready.token,
        progress: Some(Arc::clone(&progress)),
        blake3: false,
        bw_limit: args.bw_limit,
    };
    let mut session = probed;
    let send_result = match transport {
        Transport::Tcp => {
            let port = match tcp_port {
                Some(port) => port,
                None => {
                    let _ = stop_tx.send(());
                    let _ = progress_thread.join();
                    return Err(QsyncError::Protocol(
                        "server did not offer a tcp port".into(),
                    ));
                }
            };
            match connect_sender_stdio_tcp(
                &args,
                auto_bbr,
                port,
                direct_host.as_deref(),
                &tunnel_addrs,
            ) {
                Ok(streams) => {
                    for stream in &streams {
                        crate::tcp::apply_socket_buffer(stream, args.tcp_socket_buffer, "sender");
                    }
                    send(options, streams)
                }
                Err(err) => Err(err),
            }
        }
        Transport::Quic => match direct_host.as_deref() {
            Some(host) => match connect_quic_streams(
                host,
                ready.quic.as_ref(),
                &mut session,
                args.parallel,
                args.connect_timeout,
                args.idle_timeout,
                args.quic_udp_buffer,
            ) {
                Ok(streams) => send_streams(options, streams),
                Err(err) => Err(err),
            },
            None => Err(QsyncError::Config(
                "quic receive requires --data-host or SSH_CONNECTION to determine the receiver address"
                    .into(),
            )),
        },
    };
    let _ = stop_tx.send(());
    let _ = progress_thread.join();
    let stats = send_result?;
    channel.send(&ControlMessage::Finish)?;
    finish_result(&mut channel)?;
    drop(session);
    eprintln!(
        "qsync: sent {} bytes in {:.3}s ({:.1} MiB/s), {} chunks, {} resumed",
        stats.bytes_sent,
        stats.elapsed.as_secs_f64(),
        throughput_mib_s(stats.bytes_sent, stats.elapsed),
        stats.total_chunks,
        stats.resumed_chunks,
    );
    Ok(())
}

fn send_control_error(channel: &mut impl ControlTransport, err: &QsyncError) {
    let _ = channel.send(&ControlMessage::Error {
        code: err.code().as_u32(),
        message: err.to_string(),
    });
}

fn validate_sender_stdio_args(args: &SenderStdioArgs) -> Result<()> {
    if args.bw_limit == Some(0) {
        return Err(QsyncError::Config(
            "--bw-limit must be greater than zero".into(),
        ));
    }
    if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&args.parallel) {
        return Err(QsyncError::Config(format!(
            "parallel must be {MIN_PARALLEL}..={MAX_PARALLEL}"
        )));
    }
    if let Some(chunk_size) = args.chunk_size {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size)
            || chunk_size % CHUNK_SIZE_ALIGNMENT != 0
        {
            return Err(QsyncError::Config(format!(
                "chunk size must be {MIN_CHUNK_SIZE}..={MAX_CHUNK_SIZE} and {CHUNK_SIZE_ALIGNMENT}-byte aligned"
            )));
        }
    }
    let protocol = parse_protocol(&args.protocol)?;
    if args.data_path == ReceiveDataPath::Ssh && protocol == Protocol::Quic {
        return Err(QsyncError::Config(
            "--protocol quic cannot be used with --data-path ssh; SSH forwarding supports TCP only"
                .into(),
        ));
    }
    if args.data_path != ReceiveDataPath::Ssh && protocol != Protocol::Tcp {
        validate_quic_settings(args.parallel, args.quic_connections, None)?;
    }
    if let Some(host) = args.data_host.as_deref() {
        if host.trim().is_empty() {
            return Err(QsyncError::Config("--data-host must not be empty".into()));
        }
    }
    let memory_limit = parse_memory_limit(&args.memory_limit)?;
    let _ = MemoryBudget::detect_with_extra(memory_limit, args.parallel, 0)?;
    Ok(())
}

fn parse_ssh_connection_host(value: &str) -> Option<String> {
    let first = value.split_whitespace().next()?;
    let host = first.trim_matches(|ch| ch == '[' || ch == ']');
    if host.is_empty() {
        None
    } else {
        Some(host.to_string())
    }
}

fn resolve_direct_host(explicit: Option<&str>) -> Result<Option<String>> {
    if let Some(host) = explicit {
        let host = host.trim();
        if host.is_empty() {
            return Err(QsyncError::Config("--data-host must not be empty".into()));
        }
        return Ok(Some(host.to_string()));
    }
    Ok(std::env::var("SSH_CONNECTION")
        .ok()
        .and_then(|value| parse_ssh_connection_host(&value)))
}

fn connect_sender_stdio_tcp(
    args: &SenderStdioArgs,
    auto_bbr: bool,
    port: u16,
    direct_host: Option<&str>,
    tunnel_addrs: &[SocketAddr],
) -> Result<Vec<TcpStream>> {
    match args.data_path {
        ReceiveDataPath::Ssh => {
            if tunnel_addrs.is_empty() {
                return Err(QsyncError::Config(
                    "--connect is required with --data-path ssh".into(),
                ));
            }
            connect_loopback_streams(tunnel_addrs, args.parallel, args.connect_timeout)
        }
        ReceiveDataPath::Direct => {
            let host = direct_host.ok_or_else(|| {
                QsyncError::Config(
                    "direct receive requires --data-host or SSH_CONNECTION to determine the receiver address"
                        .into(),
                )
            })?;
            connect_streams(host, port, args.parallel, args.connect_timeout, auto_bbr).map_err(
                |failure| match failure {
                    DirectConnectFailure::NoneEstablished(error) => error,
                    DirectConnectFailure::Partial { error, .. } => error,
                },
            )
        }
        ReceiveDataPath::Auto => match direct_host {
            Some(host) => {
                match connect_streams(host, port, args.parallel, args.connect_timeout, auto_bbr) {
                    Ok(streams) => Ok(streams),
                    Err(DirectConnectFailure::NoneEstablished(direct_error)) => {
                        if tunnel_addrs.is_empty() {
                            return Err(direct_error);
                        }
                        tracing::warn!(
                            error = %direct_error,
                            "direct TCP data connection failed; falling back to SSH reverse tunnel"
                        );
                        connect_loopback_streams(tunnel_addrs, args.parallel, args.connect_timeout)
                            .map_err(|tunnel_error| {
                                tunnel_fallback_error(direct_error, tunnel_error)
                            })
                    }
                    Err(DirectConnectFailure::Partial { established, error }) => {
                        Err(partial_direct_error(established, args.parallel, error))
                    }
                }
            }
            None => {
                if tunnel_addrs.is_empty() {
                    return Err(QsyncError::Config(
                        "auto receive has neither a direct receiver address nor an SSH reverse tunnel endpoint"
                            .into(),
                    ));
                }
                tracing::warn!("direct receive address unavailable; using SSH reverse tunnel");
                connect_loopback_streams(tunnel_addrs, args.parallel, args.connect_timeout)
            }
        },
    }
}

fn parse_connect_addr(value: &str) -> Result<SocketAddr> {
    let address: SocketAddr = value
        .parse()
        .map_err(|err| QsyncError::Config(format!("invalid --connect {value:?}: {err}")))?;
    if address.port() == 0 || !address.ip().is_loopback() {
        return Err(QsyncError::Config(format!(
            "--connect must be a non-zero loopback address, got {address}"
        )));
    }
    Ok(address)
}

fn connect_loopback_streams(
    endpoints: &[SocketAddr],
    count: usize,
    timeout: Duration,
) -> Result<Vec<TcpStream>> {
    if endpoints.is_empty() {
        return Err(QsyncError::Config(
            "no SSH reverse tunnel endpoint available".into(),
        ));
    }
    let mut streams = Vec::with_capacity(count);
    for index in 0..count {
        let address = endpoints[index % endpoints.len()];
        let deadline = Instant::now() + timeout;
        let stream = loop {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(QsyncError::DataConnection(format!(
                    "timed out connecting to receive data port at {address}; check AllowTcpForwarding on the source sshd"
                )));
            }
            match TcpStream::connect_timeout(&address, remaining) {
                Ok(stream) => break stream,
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(QsyncError::DataConnection(format!(
                            "timed out connecting to receive data port at {address}: {err}; check AllowTcpForwarding on the source sshd"
                        )));
                    }
                    thread::sleep(remaining.min(TUNNEL_CONNECT_RETRY));
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    return Err(QsyncError::DataConnection(format!(
                        "connect receive data port at {address}: {err}"
                    )));
                }
            }
        };
        stream.set_nodelay(true).ok();
        streams.push(stream);
    }
    Ok(streams)
}

const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
const PROGRESS_LOG_INTERVAL: Duration = Duration::from_secs(10);
const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * MIB;

/// Bytes already committed before this run, derived from the resume bitmap.
fn completed_bytes(bitmap: &Bitmap, chunk_size: u32, file_size: u64) -> u64 {
    let chunk_size = u64::from(chunk_size);
    (0..bitmap.chunk_count())
        .filter(|id| bitmap.is_set(*id).unwrap_or(false))
        .map(|id| {
            let offset = id.saturating_mul(chunk_size);
            file_size.saturating_sub(offset).min(chunk_size)
        })
        .sum()
}

/// Refresh a one-line progress display on a TTY, or log every 10 seconds /
/// 10 percent otherwise. Clears the TTY line when stopped.
fn spawn_progress(
    progress: Arc<Progress>,
    total_bytes: u64,
    resumed_bytes: u64,
) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let handle = thread::Builder::new()
        .name("qsync-progress".into())
        .spawn(move || {
            let interactive = std::io::stderr().is_terminal();
            let mut last_bytes = 0u64;
            let mut last_sample = Instant::now();
            let mut last_log = last_sample;
            let mut last_percent = 0u64;
            let mut rate = 0.0f64;
            loop {
                match stop_rx.recv_timeout(PROGRESS_INTERVAL) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let now = Instant::now();
                let bytes = progress.bytes();
                let elapsed = now.duration_since(last_sample).as_secs_f64();
                if elapsed > 0.0 {
                    let instant = bytes.saturating_sub(last_bytes) as f64 / MIB / elapsed;
                    rate = if rate == 0.0 {
                        instant
                    } else {
                        rate * 0.7 + instant * 0.3
                    };
                }
                last_bytes = bytes;
                last_sample = now;

                let done = resumed_bytes.saturating_add(bytes).min(total_bytes);
                let percent = done
                    .saturating_mul(100)
                    .checked_div(total_bytes)
                    .unwrap_or(100);
                let line = format_progress(done, total_bytes, rate);
                if interactive {
                    eprint!("\r{line}\x1b[K");
                } else if now.duration_since(last_log) >= PROGRESS_LOG_INTERVAL
                    || percent / 10 > last_percent / 10
                {
                    eprintln!("{line}");
                    last_log = now;
                }
                last_percent = percent;
            }
            if interactive {
                eprint!("\r\x1b[2K");
            }
        })
        .expect("spawn progress thread");
    (stop_tx, handle)
}

fn format_progress(done: u64, total: u64, rate_mib_s: f64) -> String {
    let percent = if total == 0 {
        100.0
    } else {
        done.min(total) as f64 / total as f64 * 100.0
    };
    let (unit, scale) = if total as f64 >= GIB {
        ("GiB", GIB)
    } else if total as f64 >= MIB {
        ("MiB", MIB)
    } else {
        ("KiB", 1024.0)
    };
    let eta_seconds = if done >= total {
        0.0
    } else if rate_mib_s > 0.01 {
        (total - done) as f64 / (rate_mib_s * MIB)
    } else {
        f64::INFINITY
    };
    format!(
        "qsync: {:5.1}% {:.2}/{:.2} {unit} {:6.1} MiB/s ETA {}",
        percent,
        done as f64 / scale,
        total as f64 / scale,
        rate_mib_s,
        format_eta(eta_seconds)
    )
}

fn format_eta(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "--".into();
    }
    let seconds = seconds.ceil().max(0.0) as u64;
    if seconds >= 3600 {
        format!("{}h{:02}m", seconds / 3600, (seconds % 3600) / 60)
    } else if seconds >= 60 {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

fn send_quic(
    args: &SendArgs,
    remote: &RemoteSpec,
    quic_info: Option<&QuicInfo>,
    session: &mut Option<quic::QuicSession>,
    options: SenderOptions,
) -> Result<SenderStats> {
    let streams = connect_quic_streams(
        &remote.connect_host,
        quic_info,
        session,
        args.parallel,
        args.connect_timeout,
        args.idle_timeout,
        args.quic_udp_buffer,
    )?;
    send_streams(options, streams)
}

fn connect_quic_streams(
    host: &str,
    quic_info: Option<&QuicInfo>,
    session: &mut Option<quic::QuicSession>,
    parallel: usize,
    connect_timeout: Duration,
    idle_timeout: Duration,
    quic_udp_buffer: u64,
) -> Result<Vec<DataStream>> {
    let info = quic_info.ok_or_else(|| QsyncError::Protocol("server did not offer quic".into()))?;
    let cert_hash = decode_fixed::<32>(&info.cert_hash, "ready.quic.cert_hash")?;
    let udp_buffer = quic_udp_buffer_per_connection(quic_udp_buffer, info.connections as usize);
    let streams = if let Some(existing) = session.as_mut() {
        if info.ports.len() > 1 {
            quic::connect_more(
                existing,
                host,
                &info.ports[1..],
                cert_hash,
                connect_timeout,
                idle_timeout,
                udp_buffer,
            )?;
        }
        existing.open_streams(parallel, connect_timeout)?
    } else {
        let (streams, accepted) = quic::connect(
            host,
            &info.ports,
            cert_hash,
            parallel,
            connect_timeout,
            idle_timeout,
            udp_buffer,
        )?;
        *session = Some(accepted);
        streams
    };
    Ok(streams)
}

fn finish_result(channel: &mut impl ControlTransport) -> Result<()> {
    let result = channel.recv(RESULT_TIMEOUT)?;
    match result {
        ControlMessage::Result { status, .. } => {
            if !matches!(status, qsync_core::protocol::control::ResultStatus::Ok) {
                return Err(QsyncError::Protocol("result status is not ok".into()));
            }
        }
        ControlMessage::Error { code, message } => {
            return Err(QsyncError::from_code(code, message));
        }
        other => return Err(unexpected("result", &other)),
    }
    channel.finish()
}

fn validate_args(args: &SendArgs) -> Result<Protocol> {
    if args.encrypt != "off" {
        return Err(QsyncError::Config(
            "v0.1 only supports --encrypt off".into(),
        ));
    }
    if args.bw_limit == Some(0) {
        return Err(QsyncError::Config(
            "--bw-limit must be greater than zero".into(),
        ));
    }
    let protocol = parse_protocol(&args.protocol)?;
    if args.data_path == DataPath::Ssh && protocol == Protocol::Quic {
        return Err(QsyncError::Config(
            "--protocol quic cannot be used with --data-path ssh; SSH forwarding supports TCP only"
                .into(),
        ));
    }
    if args.data_path == DataPath::Socks5 && protocol == Protocol::Quic {
        return Err(QsyncError::Config(
            "--protocol quic cannot be used with --data-path socks5; SOCKS5 CONNECT supports TCP only"
                .into(),
        ));
    }
    if let Some(socket) = &args.server_socket {
        if socket.is_empty() {
            return Err(QsyncError::Config(
                "--server-socket must not be empty".into(),
            ));
        }
        let default_server_knobs = args.port_range.is_none()
            && args.quic_connections == DEFAULT_QUIC_CONNECTIONS
            && args.checkpoint_bytes == qsync_core::config::DEFAULT_CHECKPOINT_BYTES
            && args.checkpoint_interval
                == Duration::from_millis(qsync_core::config::DEFAULT_CHECKPOINT_INTERVAL_MS)
            && args.idle_timeout == Duration::from_secs(60)
            && args.write_mode == WriteMode::Buffered;
        if !default_server_knobs {
            return Err(QsyncError::Config(
                "--port-range, --quic-connections, --checkpoint-bytes, --checkpoint-interval, --idle-timeout and --write-mode apply at persistent server startup; do not pass non-default values with --server-socket"
                    .into(),
            ));
        }
    }
    if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&args.parallel) {
        return Err(QsyncError::Config(format!(
            "parallel must be {MIN_PARALLEL}..={MAX_PARALLEL}"
        )));
    }
    if let Some(chunk_size) = args.chunk_size {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size)
            || chunk_size % CHUNK_SIZE_ALIGNMENT != 0
        {
            return Err(QsyncError::Config(format!(
                "chunk size must be {MIN_CHUNK_SIZE}..={MAX_CHUNK_SIZE} and {CHUNK_SIZE_ALIGNMENT}-byte aligned"
            )));
        }
        if args.blake3 && !chunk_size.is_power_of_two() {
            return Err(QsyncError::Config(
                "--blake3 requires a power-of-two chunk size (4/8/16/32/64 MiB)".into(),
            ));
        }
    }
    Ok(protocol)
}

/// Transport-dependent defaults. Explicit CLI values always win; otherwise
/// TCP keeps the pipelined defaults and QUIC uses one 8 MiB chunk per stream
/// (Q5 P1 measurements).
fn effective_transfer_knobs(
    chunk_size: Option<u32>,
    inflight: Option<usize>,
    transport: Transport,
) -> (u32, usize) {
    let (default_chunk_size, default_inflight) = match transport {
        Transport::Tcp => (DEFAULT_CHUNK_SIZE, MAX_INFLIGHT_CHUNKS_PER_WORKER),
        Transport::Quic => (DEFAULT_QUIC_CHUNK_SIZE, DEFAULT_QUIC_INFLIGHT_CHUNKS),
    };
    (
        chunk_size.unwrap_or(default_chunk_size),
        inflight.unwrap_or(default_inflight),
    )
}

/// Validate options that only matter when the server may serve QUIC. TCP-only
/// transfers keep the v0.1 behavior and ignore `--quic-connections`.
fn validate_quic_options(args: &SendArgs, server_transport: ServerTransport) -> Result<()> {
    if server_transport == ServerTransport::Tcp {
        return Ok(());
    }
    validate_quic_settings(
        args.parallel,
        args.quic_connections,
        args.port_range.as_deref(),
    )
}

pub(crate) fn validate_quic_settings(
    parallel: usize,
    quic_connections: usize,
    port_range: Option<&str>,
) -> Result<()> {
    if quic_connections > parallel {
        return Err(QsyncError::Config(format!(
            "--quic-connections {quic_connections} must not exceed --parallel {parallel}"
        )));
    }
    if let Some(range) = port_range {
        let (start, end) = parse_port_range(range)?;
        let available = end as usize - start as usize + 1;
        if available < quic_connections {
            return Err(QsyncError::Config(format!(
                "port range {range} has {available} ports but --quic-connections {quic_connections} requires {quic_connections}"
            )));
        }
    }
    Ok(())
}

pub(crate) fn parse_port_range(range: &str) -> Result<(u16, u16)> {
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

pub(crate) fn parse_protocol(value: &str) -> Result<Protocol> {
    match value {
        "tcp" => Ok(Protocol::Tcp),
        "quic" => Ok(Protocol::Quic),
        "auto" => Ok(Protocol::Auto),
        other => Err(QsyncError::Config(format!(
            "unsupported --protocol {other:?}; expected tcp, quic or auto"
        ))),
    }
}

fn server_transport_for(
    protocol: Protocol,
    bbr_available: bool,
    data_path: DataPath,
) -> ServerTransport {
    if matches!(data_path, DataPath::Ssh | DataPath::Socks5) {
        return ServerTransport::Tcp;
    }
    match protocol {
        Protocol::Tcp => ServerTransport::Tcp,
        Protocol::Quic => ServerTransport::Quic,
        Protocol::Auto if bbr_available => ServerTransport::Tcp,
        Protocol::Auto => ServerTransport::Both,
    }
}

fn validate_memory(
    args: &SendArgs,
    server_transport: ServerTransport,
    quic_connections: usize,
) -> Result<()> {
    validate_memory_settings(
        &args.memory_limit,
        args.parallel,
        server_transport,
        quic_connections,
        args.quic_udp_buffer,
    )
}

fn validate_memory_settings(
    memory_limit: &str,
    parallel: usize,
    server_transport: ServerTransport,
    quic_connections: usize,
    quic_udp_buffer: u64,
) -> Result<()> {
    let memory_limit = parse_memory_limit(memory_limit)?;
    // `both` reserves QUIC buffers even when the probe later selects TCP;
    // the check is intentionally conservative.
    let extra = match server_transport {
        ServerTransport::Tcp => 0,
        ServerTransport::Quic | ServerTransport::Both => {
            qsync_core::resource::quic_overhead(parallel, quic_connections, quic_udp_buffer)
        }
    };
    let budget = MemoryBudget::detect_with_extra(memory_limit, parallel, extra)?;
    tracing::debug!(
        available = budget.available,
        budget = budget.budget,
        required = budget.required,
        "memory budget"
    );
    Ok(())
}

fn validate_offered_quic_connections(connections: usize, parallel: usize) -> Result<()> {
    if connections > parallel {
        return Err(QsyncError::Config(format!(
            "server offered {connections} QUIC connections but --parallel is {parallel}"
        )));
    }
    Ok(())
}

/// Select a data transport when the server is already running. The startup
/// `--transport` setting is authoritative, so validate QUIC and memory
/// options against what `Ready` actually offers.
fn select_persistent_transport(
    host: &str,
    args: &SendArgs,
    protocol: Protocol,
    auto_bbr: bool,
    tcp_port: Option<u16>,
    quic_info: Option<&QuicInfo>,
    probed: &mut Option<quic::QuicSession>,
) -> Result<Transport> {
    if matches!(args.data_path, DataPath::Ssh | DataPath::Socks5) {
        if tcp_port.is_none() {
            return Err(QsyncError::Protocol(
                "server did not offer tcp transport".into(),
            ));
        }
        validate_memory(args, ServerTransport::Tcp, 1)?;
        return Ok(Transport::Tcp);
    }
    match protocol {
        Protocol::Tcp => {
            if tcp_port.is_none() {
                return Err(QsyncError::Protocol(
                    "server did not offer tcp transport".into(),
                ));
            }
            validate_memory(args, ServerTransport::Tcp, 1)?;
            Ok(Transport::Tcp)
        }
        Protocol::Quic => {
            let info = quic_info.ok_or_else(|| {
                QsyncError::Protocol("server did not offer quic transport".into())
            })?;
            let connections = info.connections as usize;
            validate_offered_quic_connections(connections, args.parallel)?;
            validate_memory(args, ServerTransport::Quic, connections)?;
            Ok(Transport::Quic)
        }
        Protocol::Auto => match (tcp_port, quic_info) {
            (Some(_), None) => {
                validate_memory(args, ServerTransport::Tcp, 1)?;
                Ok(Transport::Tcp)
            }
            (None, Some(info)) => {
                let connections = info.connections as usize;
                validate_offered_quic_connections(connections, args.parallel)?;
                validate_memory(args, ServerTransport::Quic, connections)?;
                Ok(Transport::Quic)
            }
            (Some(_), Some(info)) => {
                let connections = info.connections as usize;
                if auto_bbr {
                    // Auto policy keeps TCP+BBR on senders that support it,
                    // even when the persistent server also offers QUIC.
                    validate_memory(args, ServerTransport::Tcp, 1)?;
                    Ok(Transport::Tcp)
                } else {
                    validate_offered_quic_connections(connections, args.parallel)?;
                    validate_memory(args, ServerTransport::Both, connections)?;
                    auto_select(host, args, tcp_port, quic_info, probed)
                }
            }
            (None, None) => Err(QsyncError::Protocol(
                "server offered neither tcp nor quic transport".into(),
            )),
        },
    }
}

fn auto_select(
    host: &str,
    args: &SendArgs,
    tcp_port: Option<u16>,
    quic_info: Option<&QuicInfo>,
    probed: &mut Option<quic::QuicSession>,
) -> Result<Transport> {
    auto_select_with_options(
        host,
        AutoSelectOptions {
            connect_timeout: args.connect_timeout,
            idle_timeout: args.idle_timeout,
            quic_udp_buffer: args.quic_udp_buffer,
        },
        tcp_port,
        quic_info,
        probed,
    )
}

fn auto_select_with_options(
    host: &str,
    options: AutoSelectOptions,
    tcp_port: Option<u16>,
    quic_info: Option<&QuicInfo>,
    probed: &mut Option<quic::QuicSession>,
) -> Result<Transport> {
    match (tcp_port, quic_info) {
        (Some(_), Some(info)) => {
            let cert_hash = decode_fixed::<32>(&info.cert_hash, "ready.quic.cert_hash")?;
            let port = *info
                .ports
                .first()
                .ok_or_else(|| QsyncError::Protocol("ready.quic.ports is empty".into()))?;
            let udp_buffer =
                quic_udp_buffer_per_connection(options.quic_udp_buffer, info.connections as usize);
            match quic::probe(
                host,
                port,
                cert_hash,
                options.connect_timeout,
                options.idle_timeout,
                udp_buffer,
            ) {
                Ok(session) => {
                    let rtt = session.rtt();
                    let lost = session.handshake_lost_packets();
                    let transport = select_auto_transport(rtt, lost);
                    tracing::info!(
                        rtt_ms = rtt.as_secs_f64() * 1000.0,
                        handshake_lost_packets = lost,
                        ?transport,
                        "auto selected data transport"
                    );
                    if transport == Transport::Quic {
                        *probed = Some(session);
                    }
                    Ok(transport)
                }
                Err(quic::ProbeError::Fallback(err)) => {
                    tracing::warn!(error = %err, "QUIC probe failed; falling back to TCP");
                    Ok(Transport::Tcp)
                }
                Err(quic::ProbeError::Fatal(err)) => Err(err),
            }
        }
        (Some(_), None) => {
            tracing::warn!("server did not offer QUIC; using TCP");
            Ok(Transport::Tcp)
        }
        (None, Some(_)) => Ok(Transport::Quic),
        (None, None) => Err(QsyncError::Protocol(
            "server offered neither tcp nor quic transport".into(),
        )),
    }
}

fn select_auto_transport(rtt: Duration, handshake_lost_packets: u64) -> Transport {
    if rtt >= AUTO_QUIC_RTT_THRESHOLD || handshake_lost_packets > 0 {
        Transport::Quic
    } else {
        Transport::Tcp
    }
}

fn parse_memory_limit(value: &str) -> Result<Option<u64>> {
    if value == "auto" {
        return Ok(None);
    }
    parse_size(value).map(Some).map_err(QsyncError::Config)
}

#[derive(Debug)]
struct Socks5Config {
    proxy: Socks5Proxy,
    auth: Option<Socks5Auth>,
}

fn parse_socks5_config(args: &SendArgs) -> Result<Option<Socks5Config>> {
    let has_proxy_options =
        args.socks5.is_some() || args.socks5_user.is_some() || args.socks5_password.is_some();
    if args.data_path != DataPath::Socks5 {
        if has_proxy_options {
            return Err(QsyncError::Config(
                "--socks5, --socks5-user and --socks5-password require --data-path socks5".into(),
            ));
        }
        return Ok(None);
    }

    let proxy_value = args.socks5.as_deref().ok_or_else(|| {
        QsyncError::Config("--data-path socks5 requires --socks5 host:port".into())
    })?;
    let proxy = Socks5Proxy::parse(proxy_value)?;
    let auth = match (
        args.socks5_user.as_deref(),
        args.socks5_password
            .as_ref()
            .map(|password| password.as_str()),
    ) {
        (None, None) => None,
        (Some(user), Some(password)) => Some(Socks5Auth::new(user, password)?),
        _ => {
            return Err(QsyncError::Config(
                "--socks5-user and --socks5-password must be provided together".into(),
            ));
        }
    };
    Ok(Some(Socks5Config { proxy, auth }))
}

enum DirectConnectFailure {
    NoneEstablished(QsyncError),
    Partial {
        established: usize,
        error: QsyncError,
    },
}

struct TunnelConnectFailure {
    error: QsyncError,
    established: usize,
    tunnel_exited: bool,
}

fn connect_tcp_for_path(
    args: &SendArgs,
    remote: &RemoteSpec,
    port: u16,
    auto_bbr: bool,
    socks5: Option<&Socks5Config>,
    tunnel: &mut Option<SshTunnel>,
) -> Result<Vec<TcpStream>> {
    let streams = match args.data_path {
        DataPath::Direct => connect_streams(
            &remote.connect_host,
            port,
            args.parallel,
            args.connect_timeout,
            auto_bbr,
        )
        .map_err(|failure| match failure {
            DirectConnectFailure::NoneEstablished(error) => error,
            DirectConnectFailure::Partial { error, .. } => error,
        })?,
        DataPath::Ssh => {
            let (started, streams) = start_tunnel_and_connect(
                &args.ssh,
                &remote.ssh_target,
                port,
                args.parallel,
                args.connect_timeout,
            )?;
            *tunnel = Some(started);
            streams
        }
        DataPath::Socks5 => {
            let config = socks5.ok_or_else(|| {
                QsyncError::Config("--data-path socks5 requires --socks5 host:port".into())
            })?;
            connect_socks5_streams(
                &remote.connect_host,
                port,
                config,
                args.parallel,
                args.connect_timeout,
                auto_bbr,
            )?
        }
        DataPath::Auto => match connect_streams(
            &remote.connect_host,
            port,
            args.parallel,
            args.connect_timeout,
            auto_bbr,
        ) {
            Ok(streams) => streams,
            Err(DirectConnectFailure::NoneEstablished(direct_error)) => {
                tracing::warn!(
                    error = %direct_error,
                    "direct TCP data connection failed; falling back to SSH data tunnel"
                );
                match start_tunnel_and_connect(
                    &args.ssh,
                    &remote.ssh_target,
                    port,
                    args.parallel,
                    args.connect_timeout,
                ) {
                    Ok((started, streams)) => {
                        *tunnel = Some(started);
                        streams
                    }
                    Err(tunnel_error) => {
                        return Err(tunnel_fallback_error(direct_error, tunnel_error));
                    }
                }
            }
            Err(DirectConnectFailure::Partial { established, error }) => {
                return Err(partial_direct_error(established, args.parallel, error));
            }
        },
    };
    for stream in &streams {
        crate::tcp::apply_socket_buffer(stream, args.tcp_socket_buffer, "sender");
    }
    Ok(streams)
}

fn start_tunnel_and_connect(
    ssh: &str,
    target: &str,
    remote_port: u16,
    count: usize,
    timeout: Duration,
) -> Result<(SshTunnel, Vec<TcpStream>)> {
    for attempt in 1..=TUNNEL_START_ATTEMPTS {
        let mut tunnel = SshTunnel::spawn(ssh, target, remote_port)?;
        tracing::debug!(
            attempt,
            local_port = tunnel.local_port(),
            remote_port,
            "started SSH data tunnel"
        );
        match connect_tunnel_streams(&mut tunnel, count, timeout) {
            Ok(streams) => return Ok((tunnel, streams)),
            Err(failure) => {
                if failure.established == 0
                    && failure.tunnel_exited
                    && attempt < TUNNEL_START_ATTEMPTS
                {
                    tracing::warn!(
                        attempt,
                        error = %failure.error,
                        "SSH data tunnel exited during startup; retrying with a new local port"
                    );
                    continue;
                }
                return Err(failure.error);
            }
        }
    }
    Err(QsyncError::DataConnection(
        "SSH data tunnel failed to start".into(),
    ))
}

fn connect_tunnel_streams(
    tunnel: &mut SshTunnel,
    count: usize,
    timeout: Duration,
) -> std::result::Result<Vec<TcpStream>, TunnelConnectFailure> {
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, tunnel.local_port()));
    let mut streams = Vec::with_capacity(count);
    for _ in 0..count {
        let deadline = Instant::now() + timeout;
        let stream = loop {
            match tunnel.poll_exit() {
                Ok(Some(description)) => {
                    return Err(TunnelConnectFailure {
                        error: QsyncError::DataConnection(description),
                        established: streams.len(),
                        tunnel_exited: true,
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    return Err(TunnelConnectFailure {
                        error: err,
                        established: streams.len(),
                        tunnel_exited: false,
                    });
                }
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                let error = QsyncError::DataConnection(format!(
                    "timed out connecting to SSH data tunnel at {address}; check SSH connectivity and AllowTcpForwarding on the remote sshd"
                ));
                return Err(TunnelConnectFailure {
                    error,
                    established: streams.len(),
                    tunnel_exited: false,
                });
            }
            match TcpStream::connect_timeout(&address, remaining) {
                Ok(stream) => break stream,
                Err(err) if err.kind() == std::io::ErrorKind::ConnectionRefused => {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        let error = QsyncError::DataConnection(format!(
                            "timed out connecting to SSH data tunnel at {address}: {err}; check SSH connectivity and AllowTcpForwarding on the remote sshd"
                        ));
                        return Err(TunnelConnectFailure {
                            error,
                            established: streams.len(),
                            tunnel_exited: false,
                        });
                    }
                    thread::sleep(remaining.min(TUNNEL_CONNECT_RETRY));
                }
                Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(err) => {
                    match tunnel.poll_exit() {
                        Ok(Some(description)) => {
                            let error = QsyncError::DataConnection(format!(
                                "{description}; connect {address}: {err}"
                            ));
                            return Err(TunnelConnectFailure {
                                error,
                                established: streams.len(),
                                tunnel_exited: true,
                            });
                        }
                        Ok(None) => {}
                        Err(poll_err) => {
                            return Err(TunnelConnectFailure {
                                error: poll_err,
                                established: streams.len(),
                                tunnel_exited: false,
                            });
                        }
                    }
                    let error = QsyncError::DataConnection(format!(
                        "connect SSH data tunnel at {address}: {err}; check SSH connectivity and AllowTcpForwarding on the remote sshd"
                    ));
                    return Err(TunnelConnectFailure {
                        error,
                        established: streams.len(),
                        tunnel_exited: false,
                    });
                }
            }
        };
        stream.set_nodelay(true).ok();
        streams.push(stream);
    }
    Ok(streams)
}

fn connect_socks5_streams(
    target_host: &str,
    target_port: u16,
    config: &Socks5Config,
    count: usize,
    timeout: Duration,
    bbr: bool,
) -> Result<Vec<TcpStream>> {
    let mut streams = Vec::with_capacity(count);
    for _ in 0..count {
        let stream = match crate::socks::connect(
            &config.proxy,
            target_host,
            target_port,
            config.auth.as_ref(),
            timeout,
        ) {
            Ok(stream) => stream,
            Err(err) => {
                return Err(match err {
                    QsyncError::DataConnection(message) if !streams.is_empty() => {
                        QsyncError::DataConnection(format!(
                            "{message}; established {} of {count} SOCKS5 data connections",
                            streams.len()
                        ))
                    }
                    other => other,
                });
            }
        };
        if bbr && should_set_bbr(&stream) {
            if let Err(err) = set_tcp_bbr(&stream) {
                tracing::warn!(error = %err, "failed to enable BBR on data socket");
            }
        }
        streams.push(stream);
    }
    Ok(streams)
}

fn should_set_bbr(stream: &TcpStream) -> bool {
    !stream
        .peer_addr()
        .map(|address| address.ip().is_loopback())
        .unwrap_or(false)
}

fn connect_streams(
    host: &str,
    port: u16,
    count: usize,
    timeout: Duration,
    bbr: bool,
) -> std::result::Result<Vec<TcpStream>, DirectConnectFailure> {
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|err| {
            DirectConnectFailure::NoneEstablished(QsyncError::DataConnection(format!(
                "resolve {host}:{port}: {err}"
            )))
        })?
        .collect();
    if addresses.is_empty() {
        return Err(DirectConnectFailure::NoneEstablished(
            QsyncError::DataConnection(format!("no addresses for {host}:{port}")),
        ));
    }

    if count > 1 {
        if let Some(outcome) = crate::flow_balance::connect(&addresses, count, timeout) {
            match outcome {
                crate::flow_balance::Outcome::Connected(streams) => {
                    for stream in &streams {
                        configure_direct_socket(stream, bbr);
                    }
                    return Ok(streams);
                }
                crate::flow_balance::Outcome::Failed { established, error } => {
                    if established > 0 || addresses.len() == 1 {
                        let error =
                            QsyncError::DataConnection(format!("connect {host}:{port}: {error}"));
                        return Err(if established == 0 {
                            DirectConnectFailure::NoneEstablished(error)
                        } else {
                            DirectConnectFailure::Partial { established, error }
                        });
                    }
                }
            }
        }
    }

    collect_direct_streams(host, port, count, bbr, || {
        let mut last_error = None;
        for address in &addresses {
            match TcpStream::connect_timeout(address, timeout) {
                Ok(stream) => return Ok(stream),
                Err(err) => last_error = Some(err),
            }
        }
        Err(last_error.unwrap_or_else(|| std::io::Error::other("no address")))
    })
}

fn configure_direct_socket(stream: &TcpStream, bbr: bool) {
    stream.set_nodelay(true).ok();
    if bbr {
        if let Err(err) = set_tcp_bbr(stream) {
            tracing::warn!(error = %err, "failed to enable BBR on data socket");
        }
    }
}

fn collect_direct_streams<F>(
    host: &str,
    port: u16,
    count: usize,
    bbr: bool,
    mut connect_one: F,
) -> std::result::Result<Vec<TcpStream>, DirectConnectFailure>
where
    F: FnMut() -> std::io::Result<TcpStream>,
{
    let mut streams = Vec::with_capacity(count);
    for _ in 0..count {
        let stream = match connect_one() {
            Ok(stream) => stream,
            Err(err) => {
                let error = QsyncError::DataConnection(format!("connect {host}:{port}: {err}"));
                return Err(if streams.is_empty() {
                    DirectConnectFailure::NoneEstablished(error)
                } else {
                    DirectConnectFailure::Partial {
                        established: streams.len(),
                        error,
                    }
                });
            }
        };
        configure_direct_socket(&stream, bbr);
        streams.push(stream);
    }
    Ok(streams)
}

fn partial_direct_error(established: usize, total: usize, error: QsyncError) -> QsyncError {
    match error {
        QsyncError::DataConnection(message) => QsyncError::DataConnection(format!(
            "{message}; established {established} of {total} direct TCP data connections; not mixing direct and SSH tunnel; rerun to resume"
        )),
        other => other,
    }
}

fn tunnel_fallback_error(direct_error: QsyncError, tunnel_error: QsyncError) -> QsyncError {
    let message = format!(
        "direct TCP data connection failed ({direct_error}); SSH data tunnel fallback failed ({tunnel_error}); check the remote data port or firewall, and AllowTcpForwarding on the remote sshd"
    );
    match tunnel_error {
        QsyncError::Ssh(_) => QsyncError::Ssh(message),
        _ => QsyncError::DataConnection(message),
    }
}

fn annotate_tunnel_error(error: QsyncError) -> QsyncError {
    match error {
        QsyncError::DataConnection(message)
            if !message.contains("SSH data tunnel") && !message.starts_with("server error ") =>
        {
            QsyncError::DataConnection(format!(
                "{message}; SSH data tunnel failed; check AllowTcpForwarding on the remote sshd"
            ))
        }
        other => other,
    }
}

/// Test whether this kernel accepts BBR as a per-socket congestion control.
#[cfg(target_os = "linux")]
pub(crate) fn bbr_available() -> bool {
    // SAFETY: `fd` is a socket owned by this function until `close`; the
    // option value is a valid NUL-terminated string for its length.
    unsafe {
        let fd = libc::socket(libc::AF_INET, libc::SOCK_STREAM, libc::IPPROTO_TCP);
        if fd < 0 {
            return false;
        }
        let value = b"bbr\0";
        let rc = libc::setsockopt(
            fd,
            libc::IPPROTO_TCP,
            libc::TCP_CONGESTION,
            value.as_ptr() as *const libc::c_void,
            value.len() as libc::socklen_t,
        );
        libc::close(fd);
        rc == 0
    }
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn bbr_available() -> bool {
    false
}

/// Enable BBR on a data socket selected by `auto`.
#[cfg(target_os = "linux")]
fn set_tcp_bbr(stream: &TcpStream) -> std::io::Result<()> {
    let value = b"bbr\0";
    // SAFETY: `stream` owns a valid socket; the option value is valid.
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::IPPROTO_TCP,
            libc::TCP_CONGESTION,
            value.as_ptr() as *const libc::c_void,
            value.len() as libc::socklen_t,
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(not(target_os = "linux"))]
fn set_tcp_bbr(_stream: &TcpStream) -> std::io::Result<()> {
    Ok(())
}

fn decode_fixed<const N: usize>(value: &str, field: &str) -> Result<[u8; N]> {
    let bytes = hex::decode(value)
        .map_err(|err| QsyncError::Protocol(format!("{field} is not valid hex: {err}")))?;
    bytes
        .try_into()
        .map_err(|_| QsyncError::Protocol(format!("{field} has invalid length")))
}

fn unexpected(expected: &str, message: &ControlMessage) -> QsyncError {
    let name = match message {
        ControlMessage::Ready { .. } => "ready",
        ControlMessage::FileInfo { .. } => "file_info",
        ControlMessage::Config { .. } => "config",
        ControlMessage::Error { .. } => "error",
        ControlMessage::Finish => "finish",
        ControlMessage::Result { .. } => "result",
    };
    QsyncError::Protocol(format!("expected {expected}, got {name}"))
}

fn throughput_mib_s(bytes: u64, elapsed: Duration) -> f64 {
    if elapsed.is_zero() {
        return 0.0;
    }
    bytes as f64 / (1024.0 * 1024.0) / elapsed.as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_memory_limit() {
        assert_eq!(parse_memory_limit("auto").unwrap(), None);
        assert_eq!(parse_memory_limit("512M").unwrap(), Some(512 * 1024 * 1024));
        assert!(parse_memory_limit("nope").is_err());
    }

    #[test]
    fn transport_defaults_cover_quic_and_tcp() {
        assert_eq!(qsync_core::config::DEFAULT_QUIC_CHUNK_SIZE, 8 * 1024 * 1024);
        assert_eq!(qsync_core::config::DEFAULT_QUIC_INFLIGHT_CHUNKS, 1);
        assert_eq!(
            effective_transfer_knobs(None, None, Transport::Tcp),
            (
                qsync_core::config::DEFAULT_CHUNK_SIZE,
                qsync_core::config::MAX_INFLIGHT_CHUNKS_PER_WORKER
            )
        );
        assert_eq!(
            effective_transfer_knobs(None, None, Transport::Quic),
            (8 * 1024 * 1024, 1)
        );
        assert_eq!(
            effective_transfer_knobs(Some(4 * 1024 * 1024), Some(3), Transport::Quic),
            (4 * 1024 * 1024, 3)
        );
    }

    #[test]
    fn quic_options_require_enough_streams_and_ports() {
        use clap::Parser;

        let too_many_connections = crate::cli::Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--protocol",
            "quic",
            "--parallel",
            "2",
            "--quic-connections",
            "4",
            "--port-range",
            "41000-41010",
        ])
        .unwrap();
        let crate::cli::Command::Send(args) = too_many_connections.command else {
            panic!("expected send command");
        };
        assert!(validate_quic_options(&args, ServerTransport::Quic).is_err());

        let too_few_ports = crate::cli::Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--protocol",
            "quic",
            "--parallel",
            "8",
            "--quic-connections",
            "4",
            "--port-range",
            "41000-41002",
        ])
        .unwrap();
        let crate::cli::Command::Send(args) = too_few_ports.command else {
            panic!("expected send command");
        };
        assert!(validate_quic_options(&args, ServerTransport::Quic).is_err());

        let valid = crate::cli::Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--protocol",
            "quic",
            "--parallel",
            "8",
            "--quic-connections",
            "4",
            "--port-range",
            "41000-41003",
        ])
        .unwrap();
        let crate::cli::Command::Send(args) = valid.command else {
            panic!("expected send command");
        };
        assert!(validate_quic_options(&args, ServerTransport::Quic).is_ok());
    }

    #[test]
    fn parses_protocol_values() {
        assert_eq!(parse_protocol("tcp").unwrap(), Protocol::Tcp);
        assert_eq!(parse_protocol("quic").unwrap(), Protocol::Quic);
        assert_eq!(parse_protocol("auto").unwrap(), Protocol::Auto);
        assert!(parse_protocol("udp").is_err());
    }

    #[test]
    fn maps_auto_to_server_transport() {
        assert_eq!(
            server_transport_for(Protocol::Auto, true, DataPath::Auto),
            ServerTransport::Tcp
        );
        assert_eq!(
            server_transport_for(Protocol::Auto, false, DataPath::Auto),
            ServerTransport::Both
        );
        assert_eq!(
            server_transport_for(Protocol::Tcp, true, DataPath::Auto),
            ServerTransport::Tcp
        );
        assert_eq!(
            server_transport_for(Protocol::Quic, false, DataPath::Auto),
            ServerTransport::Quic
        );
        assert_eq!(
            server_transport_for(Protocol::Auto, false, DataPath::Ssh),
            ServerTransport::Tcp
        );
        assert_eq!(
            server_transport_for(Protocol::Auto, false, DataPath::Socks5),
            ServerTransport::Tcp
        );
        assert_eq!(
            server_transport_for(Protocol::Quic, false, DataPath::Socks5),
            ServerTransport::Tcp
        );
        assert_eq!(
            server_transport_for(Protocol::Tcp, true, DataPath::Direct),
            ServerTransport::Tcp
        );
    }

    #[test]
    fn ssh_data_path_rejects_quic() {
        use clap::Parser;

        let cli = crate::cli::Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--protocol",
            "quic",
            "--data-path",
            "ssh",
        ])
        .unwrap();
        let crate::cli::Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        let err = validate_args(&args).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--data-path ssh"), "{err}");

        let cli = crate::cli::Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--protocol",
            "auto",
            "--data-path",
            "ssh",
        ])
        .unwrap();
        let crate::cli::Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(validate_args(&args).unwrap(), Protocol::Auto);
    }

    #[test]
    fn socks5_data_path_rejects_quic_and_validates_proxy_options() {
        use clap::Parser;

        let parse_send = |extra: &[&str]| {
            let mut argv = vec!["qsync", "send", "source.bin", "host:/dest.bin"];
            argv.extend_from_slice(extra);
            let cli = crate::cli::Cli::try_parse_from(argv).unwrap();
            let crate::cli::Command::Send(args) = cli.command else {
                panic!("expected send command");
            };
            args
        };

        let args = parse_send(&[
            "--protocol",
            "quic",
            "--data-path",
            "socks5",
            "--socks5",
            "127.0.0.1:1080",
        ]);
        let err = validate_args(&args).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--data-path socks5"), "{err}");

        let args = parse_send(&[
            "--protocol",
            "auto",
            "--data-path",
            "socks5",
            "--socks5",
            "127.0.0.1:1080",
        ]);
        assert_eq!(validate_args(&args).unwrap(), Protocol::Auto);
        let config = parse_socks5_config(&args).unwrap().unwrap();
        assert_eq!(config.proxy.host, "127.0.0.1");
        assert_eq!(config.proxy.port, 1080);
        assert!(config.auth.is_none());

        let args = parse_send(&["--data-path", "socks5"]);
        let err = parse_socks5_config(&args).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--socks5"), "{err}");

        let args = parse_send(&["--socks5", "127.0.0.1:1080"]);
        let err = parse_socks5_config(&args).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--data-path socks5"), "{err}");

        let args = parse_send(&[
            "--data-path",
            "socks5",
            "--socks5",
            "127.0.0.1:1080",
            "--socks5-user",
            "alice",
        ]);
        let err = parse_socks5_config(&args).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("provided together"), "{err}");

        let args = parse_send(&[
            "--data-path",
            "socks5",
            "--socks5",
            "127.0.0.1:1080",
            "--socks5-user",
            "alice",
            "--socks5-password",
            "secret",
        ]);
        let config = parse_socks5_config(&args).unwrap().unwrap();
        assert!(config.auth.is_some());
    }

    #[test]
    fn server_socket_allows_quic_and_rejects_server_side_knobs() {
        use clap::Parser;

        let parse_send = |extra: &[&str]| {
            let mut argv = vec![
                "qsync",
                "send",
                "source.bin",
                "host:/dest.bin",
                "--server-socket",
                "/tmp/qsync.sock",
            ];
            argv.extend_from_slice(extra);
            let cli = crate::cli::Cli::try_parse_from(argv).unwrap();
            let crate::cli::Command::Send(args) = cli.command else {
                panic!("expected send command");
            };
            args
        };

        assert_eq!(validate_args(&parse_send(&[])).unwrap(), Protocol::Auto);
        assert_eq!(
            validate_args(&parse_send(&["--protocol", "quic"])).unwrap(),
            Protocol::Quic
        );
        assert_eq!(
            validate_args(&parse_send(&["--tcp-socket-buffer", "32MiB"])).unwrap(),
            Protocol::Auto
        );
        assert_eq!(
            validate_args(&parse_send(&["--bw-limit", "8m"])).unwrap(),
            Protocol::Auto
        );

        for extra in [
            &["--port-range", "41000-41010"][..],
            &["--quic-connections", "2"][..],
            &["--checkpoint-bytes", "32MiB"][..],
            &["--checkpoint-interval", "500ms"][..],
            &["--idle-timeout", "30s"][..],
            &["--write-mode", "direct"][..],
        ] {
            let err = validate_args(&parse_send(extra)).unwrap_err();
            assert_eq!(err.exit_code(), 2, "{extra:?}");
            assert!(err.to_string().contains("--server-socket"), "{err}");
        }

        let mut empty = parse_send(&[]);
        empty.server_socket = Some(String::new());
        let err = validate_args(&empty).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("--server-socket"), "{err}");
    }

    #[test]
    fn bbr_is_skipped_for_loopback_socks_streams() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let client = TcpStream::connect(address).unwrap();
        let (_server, _) = listener.accept().unwrap();
        assert!(!should_set_bbr(&client));
    }

    #[test]
    fn direct_connect_failures_distinguish_zero_and_partial_establishment() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let mut calls = 0;
        let result = collect_direct_streams("example", 9, 2, false, || {
            calls += 1;
            if calls == 1 {
                TcpStream::connect(address)
            } else {
                Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionRefused,
                    "refused",
                ))
            }
        });
        match result {
            Err(DirectConnectFailure::Partial { established, error }) => {
                assert_eq!(established, 1);
                assert!(
                    error.to_string().contains("connect example:9: refused"),
                    "{error}"
                );
            }
            _ => panic!("expected partial direct connect failure"),
        }

        let result = collect_direct_streams("example", 9, 2, false, || {
            Err(std::io::Error::new(
                std::io::ErrorKind::ConnectionRefused,
                "refused",
            ))
        });
        match result {
            Err(DirectConnectFailure::NoneEstablished(error)) => {
                assert!(
                    error.to_string().contains("connect example:9: refused"),
                    "{error}"
                );
            }
            _ => panic!("expected zero-established direct connect failure"),
        }
    }

    #[test]
    fn partial_direct_error_preserves_code_and_mentions_resume() {
        let err = partial_direct_error(
            1,
            2,
            QsyncError::DataConnection("connect host:1: refused".into()),
        );
        assert_eq!(err.exit_code(), 4);
        let text = err.to_string();
        assert!(text.contains("established 1 of 2"), "{text}");
        assert!(text.contains("not mixing direct and SSH tunnel"), "{text}");
        assert!(text.contains("rerun to resume"), "{text}");
    }

    #[test]
    fn tunnel_fallback_error_keeps_spawn_error_class() {
        let err = tunnel_fallback_error(
            QsyncError::DataConnection("connect host:1: refused".into()),
            QsyncError::Ssh("spawn ssh for SSH data tunnel: not found".into()),
        );
        assert_eq!(err.exit_code(), 3);
        assert!(err.to_string().contains("SSH data tunnel"), "{err}");

        let err = tunnel_fallback_error(
            QsyncError::DataConnection("connect host:1: refused".into()),
            QsyncError::DataConnection("timed out connecting to SSH data tunnel".into()),
        );
        assert_eq!(err.exit_code(), 4);
        assert!(err.to_string().contains("AllowTcpForwarding"), "{err}");
    }

    #[test]
    fn tunnel_send_errors_are_annotated_once() {
        let err = annotate_tunnel_error(QsyncError::DataConnection(
            "connection closed before AUTH_OK".into(),
        ));
        let text = err.to_string();
        assert!(text.contains("SSH data tunnel"), "{text}");
        assert!(text.contains("AllowTcpForwarding"), "{text}");
        let annotated = annotate_tunnel_error(err);
        assert_eq!(
            annotated.to_string().matches("AllowTcpForwarding").count(),
            1
        );

        let server_error = annotate_tunnel_error(QsyncError::DataConnection(
            "server error 8: disk full".into(),
        ));
        let text = server_error.to_string();
        assert!(text.contains("disk full"), "{text}");
        assert!(!text.contains("AllowTcpForwarding"), "{text}");
    }

    #[test]
    fn auto_selection_uses_rtt_and_handshake_loss() {
        assert_eq!(
            select_auto_transport(Duration::from_millis(9), 0),
            Transport::Tcp
        );
        assert_eq!(
            select_auto_transport(Duration::from_millis(10), 0),
            Transport::Quic
        );
        assert_eq!(
            select_auto_transport(Duration::from_millis(1), 1),
            Transport::Quic
        );
    }

    #[test]
    fn formats_eta() {
        assert_eq!(format_eta(0.0), "0s");
        assert_eq!(format_eta(59.2), "1m00s");
        assert_eq!(format_eta(65.0), "1m05s");
        assert_eq!(format_eta(3600.0), "1h00m");
        assert_eq!(format_eta(3661.0), "1h01m");
        assert_eq!(format_eta(f64::INFINITY), "--");
    }

    #[test]
    fn formats_progress_line() {
        let line = format_progress(5 * 1024 * 1024, 10 * 1024 * 1024, 5.0);
        assert!(line.contains("50.0%"), "{line}");
        assert!(line.contains("5.00/10.00 MiB"), "{line}");
        assert!(line.contains("5.0 MiB/s"), "{line}");

        let line = format_progress(1024 * 1024 * 1024, 10 * 1024 * 1024 * 1024, 100.0);
        assert!(line.contains("1.00/10.00 GiB"), "{line}");
    }

    #[test]
    fn computes_resumed_bytes_from_bitmap() {
        let mut bitmap = Bitmap::new(3).unwrap();
        bitmap.set(0).unwrap();
        bitmap.set(2).unwrap();
        assert_eq!(
            completed_bytes(&bitmap, 4 * 1024 * 1024, 9 * 1024 * 1024),
            5 * 1024 * 1024
        );
    }

    #[test]
    fn parses_ssh_connection_client_host() {
        assert_eq!(
            parse_ssh_connection_host("192.0.2.1 1234 192.0.2.2 22").as_deref(),
            Some("192.0.2.1")
        );
        assert_eq!(
            parse_ssh_connection_host("2001:db8::1 1234 2001:db8::2 22").as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(
            parse_ssh_connection_host("[2001:db8::1] 1234 [2001:db8::2] 22").as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(parse_ssh_connection_host("   "), None);
    }

    #[test]
    fn sender_stdio_connect_requires_nonzero_loopback() {
        assert_eq!(
            parse_connect_addr("127.0.0.1:41000").unwrap(),
            "127.0.0.1:41000".parse::<SocketAddr>().unwrap()
        );
        assert!(parse_connect_addr("127.0.0.1:0").is_err());
        assert!(parse_connect_addr("0.0.0.0:41000").is_err());
        assert!(parse_connect_addr("192.0.2.1:41000").is_err());
        assert!(parse_connect_addr("not-an-addr").is_err());
    }
}
