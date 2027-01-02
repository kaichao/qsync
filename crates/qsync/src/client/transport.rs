//! Client-side data connection setup for direct TCP, SSH tunnels, SOCKS5 and QUIC.

use std::net::{TcpStream, ToSocketAddrs};
#[cfg(target_os = "linux")]
use std::os::fd::AsRawFd;
use std::time::Duration;

use qsync_core::protocol::control::QuicInfo;
use qsync_core::resource::quic_udp_buffer_per_connection;
use qsync_core::transfer::DataStream;
use qsync_core::transfer::sender::{SenderOptions, SenderStats, send_streams};
use qsync_core::{QsyncError, Result};

use crate::cli::{DataPath, SendArgs};
use crate::quic;
use crate::ssh::RemoteSpec;
use crate::ssh_carriers::{
    SshCarrier, connect_local_tunnel_streams, resolve_ssh_carrier_count, start_local_tunnels,
};

use super::decode_fixed;
use super::options::Socks5Config;

pub(super) fn send_quic(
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

pub(super) fn connect_quic_streams(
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

pub(super) enum DirectConnectFailure {
    NoneEstablished(QsyncError),
    Partial {
        established: usize,
        error: QsyncError,
    },
}

pub(super) fn connect_tcp_for_path(
    args: &SendArgs,
    remote: &RemoteSpec,
    port: u16,
    auto_bbr: bool,
    socks5: Option<&Socks5Config>,
    tunnel: &mut Option<Vec<SshCarrier>>,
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
            let carrier_count = resolve_ssh_carrier_count(args.ssh_carriers, args.parallel)?;
            let (started, streams) = start_tunnel_and_connect(
                &args.ssh,
                &remote.ssh_target,
                port,
                carrier_count,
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
                let carrier_count = resolve_ssh_carrier_count(args.ssh_carriers, args.parallel)?;
                match start_tunnel_and_connect(
                    &args.ssh,
                    &remote.ssh_target,
                    port,
                    carrier_count,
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
    carrier_count: usize,
    stream_count: usize,
    timeout: Duration,
) -> Result<(Vec<SshCarrier>, Vec<TcpStream>)> {
    let mut carriers = start_local_tunnels(ssh, target, remote_port, carrier_count)?;
    match connect_local_tunnel_streams(&mut carriers, stream_count, timeout) {
        Ok(streams) => Ok((carriers, streams)),
        Err(failure) => {
            tracing::debug!(
                established = failure.established,
                tunnel_exited = failure.tunnel_exited,
                "SSH data tunnel stream connection failed"
            );
            Err(failure.error)
        }
    }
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

pub(super) fn connect_streams(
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

pub(super) fn partial_direct_error(
    established: usize,
    total: usize,
    error: QsyncError,
) -> QsyncError {
    match error {
        QsyncError::DataConnection(message) => QsyncError::DataConnection(format!(
            "{message}; established {established} of {total} direct TCP data connections; not mixing direct and SSH tunnel; rerun to resume"
        )),
        other => other,
    }
}

pub(super) fn tunnel_fallback_error(
    direct_error: QsyncError,
    tunnel_error: QsyncError,
) -> QsyncError {
    let message = format!(
        "direct TCP data connection failed ({direct_error}); SSH data tunnel fallback failed ({tunnel_error}); check the remote data port or firewall, and AllowTcpForwarding on the remote sshd"
    );
    match tunnel_error {
        QsyncError::Ssh(_) => QsyncError::Ssh(message),
        _ => QsyncError::DataConnection(message),
    }
}

pub(super) fn annotate_tunnel_error(error: QsyncError) -> QsyncError {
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

#[cfg(test)]
mod tests {
    use super::*;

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
}
