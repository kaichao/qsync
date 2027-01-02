//! Send-side option validation, transport selection and memory checks.

use std::time::Duration;

use qsync_core::config::{
    CHUNK_SIZE_ALIGNMENT, DEFAULT_CHUNK_SIZE, DEFAULT_QUIC_CHUNK_SIZE, DEFAULT_QUIC_CONNECTIONS,
    DEFAULT_QUIC_INFLIGHT_CHUNKS, MAX_CHUNK_SIZE, MAX_INFLIGHT_CHUNKS_PER_WORKER, MAX_PARALLEL,
    MIN_CHUNK_SIZE, MIN_PARALLEL,
};
use qsync_core::protocol::control::{QuicInfo, Transport};
use qsync_core::resource::{MemoryBudget, quic_udp_buffer_per_connection};
use qsync_core::{QsyncError, Result};

use crate::cli::{DataPath, SendArgs, ServerTransport, WriteMode, parse_size};
use crate::net::parse_port_range;
use crate::quic;
use crate::socks::{Socks5Auth, Socks5Proxy};
use crate::ssh_carriers::resolve_ssh_carrier_count;

use super::{Protocol, decode_fixed};

/// Minimum QUIC handshake RTT that selects QUIC in `auto` mode. Low-RTT
/// paths stay on TCP; see docs/quic-data-plane.md §3.3.
const AUTO_QUIC_RTT_THRESHOLD: Duration = Duration::from_millis(10);

#[derive(Debug, Clone, Copy)]
pub(super) struct AutoSelectOptions {
    pub(super) connect_timeout: Duration,
    pub(super) idle_timeout: Duration,
    pub(super) quic_udp_buffer: u64,
}

pub(super) fn validate_args(args: &SendArgs) -> Result<Protocol> {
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
    resolve_ssh_carrier_count(args.ssh_carriers, args.parallel)?;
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
pub(super) fn effective_transfer_knobs(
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
pub(super) fn validate_quic_options(
    args: &SendArgs,
    server_transport: ServerTransport,
) -> Result<()> {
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

pub(super) fn server_transport_for(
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

pub(super) fn validate_memory(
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

pub(super) fn validate_memory_settings(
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
pub(super) fn select_persistent_transport(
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

pub(super) fn auto_select(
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

pub(super) fn auto_select_with_options(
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

pub(super) fn parse_memory_limit(value: &str) -> Result<Option<u64>> {
    if value == "auto" {
        return Ok(None);
    }
    parse_size(value).map(Some).map_err(QsyncError::Config)
}

#[derive(Debug)]
pub(super) struct Socks5Config {
    pub(super) proxy: Socks5Proxy,
    pub(super) auth: Option<Socks5Auth>,
}

pub(super) fn parse_socks5_config(args: &SendArgs) -> Result<Option<Socks5Config>> {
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
    fn send_ssh_carriers_validate_parallel() {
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

        let args = parse_send(&[]);
        assert_eq!(validate_args(&args).unwrap(), Protocol::Auto);
        assert_eq!(
            resolve_ssh_carrier_count(args.ssh_carriers, args.parallel).unwrap(),
            3
        );

        let args = parse_send(&["--ssh-carriers", "3", "--parallel", "3"]);
        assert_eq!(validate_args(&args).unwrap(), Protocol::Auto);
        assert_eq!(
            resolve_ssh_carrier_count(args.ssh_carriers, args.parallel).unwrap(),
            3
        );

        for extra in [
            &["--ssh-carriers", "3", "--parallel", "2"][..],
            &[
                "--data-path",
                "direct",
                "--ssh-carriers",
                "3",
                "--parallel",
                "2",
            ][..],
        ] {
            let err = validate_args(&parse_send(extra)).unwrap_err();
            assert_eq!(err.exit_code(), 2);
            assert!(
                err.to_string()
                    .contains("--ssh-carriers 3 requires --parallel >= 3"),
                "{err}"
            );
        }

        let args = parse_send(&[
            "--data-path",
            "direct",
            "--ssh-carriers",
            "2",
            "--parallel",
            "2",
        ]);
        assert_eq!(validate_args(&args).unwrap(), Protocol::Auto);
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
}
