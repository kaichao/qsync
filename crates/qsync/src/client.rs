use std::fs;
use std::sync::Arc;
use std::time::Duration;

use qsync_core::checkpoint::{Bitmap, SourceIdentity};
use qsync_core::protocol::control::{
    ControlMessage, PROTOCOL_VERSION, QuicInfo, TOKEN_BYTES, TRANSFER_ID_BYTES, Transport,
};
use qsync_core::transfer::sender::{Progress, SenderOptions, send};
use qsync_core::{QsyncError, Result};

use crate::cli::{DataPath, SendArgs};
use crate::session::{ControlChannel, ControlTransport};
use crate::ssh::{RemoteServerOptions, parse_destination, remote_attach_command, remote_command};

mod options;
mod progress;
mod stdio;
mod transport;

pub(crate) use options::{parse_protocol, validate_quic_settings};
pub use stdio::run_sender_stdio;

use options::{
    auto_select, effective_transfer_knobs, parse_socks5_config, select_persistent_transport,
    server_transport_for, validate_args, validate_memory, validate_quic_options,
};
use progress::{completed_bytes, spawn_progress, throughput_mib_s};
use transport::{annotate_tunnel_error, bbr_available, connect_tcp_for_path, send_quic};

const READY_TIMEOUT: Duration = Duration::from_secs(10);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(60);
const RESULT_TIMEOUT: Duration = Duration::from_secs(3600);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Protocol {
    Tcp,
    Quic,
    Auto,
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
