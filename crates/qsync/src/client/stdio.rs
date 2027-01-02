//! Hidden `qsync sender --stdio` sender mode used by `qsync receive`.

use std::fs;
use std::net::{SocketAddr, TcpStream};
use std::sync::Arc;

use qsync_core::checkpoint::SourceIdentity;
use qsync_core::config::{
    CHUNK_SIZE_ALIGNMENT, MAX_CHUNK_SIZE, MAX_PARALLEL, MIN_CHUNK_SIZE, MIN_PARALLEL,
};
use qsync_core::protocol::control::{ControlMessage, Transport};
use qsync_core::resource::MemoryBudget;
use qsync_core::transfer::sender::{Progress, SenderOptions, send, send_streams};
use qsync_core::{QsyncError, Result};

use crate::cli::{ReceiveDataPath, SenderStdioArgs, ServerTransport};
use crate::session::{ControlTransport, StdioControlChannel};
use crate::ssh_carriers::connect_loopback_streams;

use super::options::{
    AutoSelectOptions, auto_select_with_options, parse_memory_limit, parse_protocol,
    validate_memory_settings, validate_quic_settings,
};
use super::progress::{completed_bytes, spawn_progress, throughput_mib_s};
use super::transport::{
    DirectConnectFailure, bbr_available, connect_quic_streams, connect_streams,
    partial_direct_error, tunnel_fallback_error,
};
use super::{Protocol, SenderHandshakeInput, finish_result, sender_handshake, wait_ready};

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

#[cfg(test)]
mod tests {
    use super::*;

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
