//! Receiver-initiated SSH pull mode: `qsync receive`.
//!
//! The receiving side initiates SSH to the source host, starts the hidden
//! `qsync sender --stdio` command, and receives data either through the same
//! SSH connection's `-R` reverse forward, through a direct reverse TCP/QUIC
//! connection from the source, or both with `--data-path auto`. Control
//! messages still use JSON Lines over SSH stdio; the data plane is the
//! existing independent frame protocol.

use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, Ipv4Addr};
use std::process::{Child, ChildStderr, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qsync_core::config::{
    CHUNK_SIZE_ALIGNMENT, MAX_CHUNK_SIZE, MAX_PARALLEL, MIN_CHUNK_SIZE, MIN_PARALLEL,
};
use qsync_core::{QsyncError, Result};

use crate::cli::{ReceiveArgs, ReceiveDataPath, ServerArgs, ServerTransport};
use crate::client::{Protocol, parse_port_range, parse_protocol, validate_quic_settings};
use crate::server::{self, ReceiveOverrides};
use crate::ssh::{
    RemoteSenderOptions, configure_pdeathsig, parse_destination, receive_auto_tunnel_command,
    receive_direct_command, remote_sender_command, reverse_carrier_command, reverse_tunnel_command,
    reverse_tunnel_forward_spec_to,
};

const RECEIVE_FORWARD_ATTEMPTS: usize = 3;
const MAX_SSH_CARRIERS: usize = 3;
const EXTRA_CARRIER_STARTUP_GRACE: Duration = Duration::from_millis(300);
const EXTRA_CARRIER_POLL_INTERVAL: Duration = Duration::from_millis(20);
const SSH_SUCCESS_TIMEOUT: Duration = Duration::from_secs(10);
const SSH_ERROR_TIMEOUT: Duration = Duration::from_secs(2);
const REMOTE_FORWARD_PORT_START: u64 = 20_000;
const REMOTE_FORWARD_PORT_SPAN: u64 = 40_000;

struct ReceivePlan {
    transport: ServerTransport,
    bind_addr: Option<IpAddr>,
    quic_bind_addr: Option<IpAddr>,
    tunnel_allowed: bool,
    /// Effective reverse SSH data carriers; zero when the path is direct or
    /// QUIC-only.
    ssh_carriers: usize,
}

struct ReverseCarrier {
    child: Child,
    remote_port: u16,
    exited: bool,
}

impl Drop for ReverseCarrier {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.exited = true;
        }
    }
}

pub fn run(args: ReceiveArgs) -> Result<()> {
    let plan = validate_args(&args)?;
    crate::cli::warn_bw_limit_idle(args.bw_limit, args.idle_timeout);
    let remote = parse_destination(&args.source)?;
    let server_args = build_server_args(&args, plan.transport);

    let listener = if matches!(plan.transport, ServerTransport::Tcp | ServerTransport::Both) {
        let listener = server::bind_receive_listener(plan.bind_addr, args.port_range.as_deref())?;
        crate::tcp::apply_socket_buffer(&listener, args.tcp_socket_buffer, "listener");
        Some(listener)
    } else {
        None
    };
    let local_port = match &listener {
        Some(listener) => Some(
            listener
                .local_addr()
                .map_err(|err| {
                    QsyncError::DataConnection(format!("get receive listener address: {err}"))
                })?
                .port(),
        ),
        None => None,
    };
    let tunnel_local_port = if plan.tunnel_allowed {
        Some(local_port.ok_or_else(|| {
            QsyncError::Internal("missing TCP listener for SSH reverse receive".into())
        })?)
    } else {
        None
    };
    let local_forward_host = forward_target_host(plan.bind_addr);
    let mut used_forward_ports = Vec::new();
    let extra_carriers = match (plan.tunnel_allowed, tunnel_local_port) {
        (true, Some(port)) if plan.ssh_carriers > 1 => start_extra_carriers(
            &args.ssh,
            &remote.ssh_target,
            &local_forward_host,
            port,
            plan.ssh_carriers - 1,
            &mut used_forward_ports,
        ),
        _ => Vec::new(),
    };
    if plan.ssh_carriers > 0 {
        tracing::debug!(
            requested = plan.ssh_carriers,
            established = 1 + extra_carriers.len(),
            remote_ports = ?extra_carriers.iter().map(|carrier| carrier.remote_port).collect::<Vec<_>>(),
            "extra SSH reverse data carriers ready"
        );
    }

    let mut last_error: Option<QsyncError> = None;
    let mut last_forward_failed = false;
    for attempt in 1..=RECEIVE_FORWARD_ATTEMPTS {
        let remote_forward_port = if plan.tunnel_allowed {
            Some(pick_unique_remote_forward_port(
                attempt as u32,
                &mut used_forward_ports,
            ))
        } else {
            None
        };
        let mut remote_forward_ports = Vec::new();
        if let Some(port) = remote_forward_port {
            remote_forward_ports.push(port);
            remote_forward_ports.extend(extra_carriers.iter().map(|carrier| carrier.remote_port));
            tracing::debug!(
                attempt,
                carriers = remote_forward_ports.len(),
                ports = ?remote_forward_ports,
                "starting receive SSH reverse carriers"
            );
        }
        let remote_command = remote_sender_command(RemoteSenderOptions {
            remote_bin: &args.remote_bin,
            source: &remote.path,
            remote_forward_ports: &remote_forward_ports,
            data_path: args.data_path,
            protocol: &args.protocol,
            data_host: args.data_host.as_deref(),
            quic_connections: args.quic_connections,
            quic_udp_buffer: args.quic_udp_buffer,
            tcp_socket_buffer: args.tcp_socket_buffer,
            parallel: args.parallel,
            chunk_size: args.chunk_size,
            inflight_chunks: args.inflight_chunks,
            bw_limit: args.bw_limit,
            memory_limit: &args.memory_limit,
            connect_timeout: args.connect_timeout,
            idle_timeout: args.idle_timeout,
            verbose: args.verbose,
        });
        let mut ssh_command = match (args.data_path, remote_forward_port) {
            (ReceiveDataPath::Ssh, Some(port)) => reverse_tunnel_command(
                &args.ssh,
                &remote.ssh_target,
                port,
                tunnel_local_port.ok_or_else(|| {
                    QsyncError::Internal("missing TCP listener for SSH reverse receive".into())
                })?,
                &remote_command,
            ),
            (ReceiveDataPath::Auto, Some(port)) => {
                let spec = reverse_tunnel_forward_spec_to(
                    &local_forward_host,
                    port,
                    tunnel_local_port.ok_or_else(|| {
                        QsyncError::Internal(
                            "missing TCP listener for auto SSH reverse receive".into(),
                        )
                    })?,
                );
                receive_auto_tunnel_command(&args.ssh, &remote.ssh_target, &spec, &remote_command)
            }
            _ => receive_direct_command(&args.ssh, &remote.ssh_target, &remote_command),
        };
        ssh_command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        configure_pdeathsig(&mut ssh_command);

        let mut child = ssh_command.spawn().map_err(|err| {
            QsyncError::Ssh(format!("spawn {} for qsync receive: {err}", args.ssh))
        })?;
        let Some(mut output) = child.stdin.take() else {
            let _ = wait_child_status(&mut child, SSH_ERROR_TIMEOUT);
            return Err(QsyncError::Ssh("SSH receive stdin is not available".into()));
        };
        let Some(input) = child.stdout.take() else {
            let _ = wait_child_status(&mut child, SSH_ERROR_TIMEOUT);
            return Err(QsyncError::Ssh(
                "SSH receive stdout is not available".into(),
            ));
        };
        let (stderr_handle, forward_failed) = match child.stderr.take() {
            Some(stderr) => spawn_stderr_forwarder(stderr),
            None => (None, Arc::new(AtomicBool::new(false))),
        };
        let attempt_listener = match listener.as_ref() {
            Some(listener) => match listener.try_clone() {
                Ok(listener) => Some(listener),
                Err(err) => {
                    drop(output);
                    let _ = wait_child_status(&mut child, SSH_ERROR_TIMEOUT);
                    join_stderr(stderr_handle);
                    return Err(QsyncError::DataConnection(format!(
                        "clone receive data listener: {err}"
                    )));
                }
            },
            None => None,
        };

        let received_any = Arc::new(AtomicBool::new(false));
        let cancel = Arc::new(AtomicBool::new(false));
        let overrides = ReceiveOverrides {
            dest_path: args.destination.clone(),
            overwrite: args.overwrite,
        };
        let result = server::run_receive_session(
            &server_args,
            input,
            &mut output,
            cancel,
            server::ReceiveDataConfig {
                listener: attempt_listener,
                quic_bind_addr: plan.quic_bind_addr,
            },
            &overrides,
            Arc::clone(&received_any),
        );
        drop(output);
        let received_any = received_any.load(Ordering::SeqCst);

        match result {
            Ok(()) => {
                let status = wait_child_status(&mut child, SSH_SUCCESS_TIMEOUT);
                join_stderr(stderr_handle);
                return match status {
                    Some(status) if status.success() => Ok(()),
                    Some(status) => Err(QsyncError::Ssh(format!(
                        "remote qsync exited with {status}"
                    ))),
                    None => Err(QsyncError::Ssh(format!(
                        "ssh did not exit within {SSH_SUCCESS_TIMEOUT:?} after receive result"
                    ))),
                };
            }
            Err(err) => {
                let status = wait_child_status(&mut child, SSH_ERROR_TIMEOUT);
                join_stderr(stderr_handle);
                let forward_failed_now = forward_failed.load(Ordering::SeqCst);
                let can_retry = attempt < RECEIVE_FORWARD_ATTEMPTS
                    && !received_any
                    && forward_failed_now
                    && matches!(status, Some(status) if !status.success());
                if can_retry {
                    tracing::warn!(
                        attempt,
                        remote_port = ?remote_forward_port,
                        error = %err,
                        "SSH reverse forwarding failed before transfer started; retrying with a new remote port"
                    );
                    last_error = Some(err);
                    last_forward_failed = true;
                    continue;
                }
                return Err(if forward_failed_now {
                    annotate_forward_error(err)
                } else if !received_any {
                    annotate_early_error(err, plan.tunnel_allowed)
                } else {
                    err
                });
            }
        }
    }

    let err = last_error
        .unwrap_or_else(|| QsyncError::DataConnection("SSH reverse receive failed".into()));
    Err(if last_forward_failed {
        annotate_forward_error(err)
    } else {
        err
    })
}

fn validate_args(args: &ReceiveArgs) -> Result<ReceivePlan> {
    if args.bw_limit == Some(0) {
        return Err(QsyncError::Config(
            "--bw-limit must be greater than zero".into(),
        ));
    }
    if args.ssh.trim().is_empty() {
        return Err(QsyncError::Config("--ssh must not be empty".into()));
    }
    if args.remote_bin.is_empty() {
        return Err(QsyncError::Config("--remote-bin must not be empty".into()));
    }
    if args.destination.as_os_str().is_empty() {
        return Err(QsyncError::Config(
            "local destination must not be empty".into(),
        ));
    }
    if args.destination.to_string_lossy().ends_with('/') {
        return Err(QsyncError::Config(
            "local destination must name a file, not a directory".into(),
        ));
    }
    if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&args.parallel) {
        return Err(QsyncError::Config(format!(
            "parallel must be {MIN_PARALLEL}..={MAX_PARALLEL}"
        )));
    }
    let resolved_ssh_carriers = match args.ssh_carriers.fixed_count() {
        Some(count) => {
            if count > args.parallel {
                return Err(QsyncError::Config(format!(
                    "--ssh-carriers {count} requires --parallel >= {count}"
                )));
            }
            count
        }
        None => args.parallel.min(MAX_SSH_CARRIERS),
    };
    if let Some(chunk_size) = args.chunk_size {
        if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&chunk_size)
            || chunk_size % CHUNK_SIZE_ALIGNMENT != 0
        {
            return Err(QsyncError::Config(format!(
                "chunk size must be {MIN_CHUNK_SIZE}..={MAX_CHUNK_SIZE} and {CHUNK_SIZE_ALIGNMENT}-byte aligned"
            )));
        }
    }
    if args.memory_limit != "auto" {
        crate::cli::parse_size(&args.memory_limit).map_err(QsyncError::Config)?;
    }
    let protocol = parse_protocol(&args.protocol)?;
    if args.data_path == ReceiveDataPath::Ssh && protocol == Protocol::Quic {
        return Err(QsyncError::Config(
            "--protocol quic cannot be used with --data-path ssh; SSH forwarding supports TCP only"
                .into(),
        ));
    }
    if args.data_path == ReceiveDataPath::Ssh && args.data_bind.is_some() {
        return Err(QsyncError::Config(
            "--data-bind requires --data-path direct or auto".into(),
        ));
    }
    if args.data_path == ReceiveDataPath::Ssh && args.data_host.is_some() {
        return Err(QsyncError::Config(
            "--data-host requires --data-path direct or auto".into(),
        ));
    }
    let data_bind =
        match args.data_bind.as_deref() {
            Some(value) => Some(value.parse::<IpAddr>().map_err(|err| {
                QsyncError::Config(format!("invalid --data-bind {value:?}: {err}"))
            })?),
            None => None,
        };
    if let Some(host) = args.data_host.as_deref() {
        if host.trim().is_empty() {
            return Err(QsyncError::Config("--data-host must not be empty".into()));
        }
    }
    if let Some(range) = args.port_range.as_deref() {
        parse_port_range(range)?;
    }
    let transport = match args.data_path {
        ReceiveDataPath::Ssh => ServerTransport::Tcp,
        ReceiveDataPath::Direct | ReceiveDataPath::Auto => match protocol {
            Protocol::Tcp => ServerTransport::Tcp,
            Protocol::Quic => ServerTransport::Quic,
            Protocol::Auto => ServerTransport::Both,
        },
    };
    if transport != ServerTransport::Tcp {
        validate_quic_settings(
            args.parallel,
            args.quic_connections,
            args.port_range.as_deref(),
        )?;
    }
    let bind_addr = match args.data_path {
        ReceiveDataPath::Ssh => Some(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        ReceiveDataPath::Direct | ReceiveDataPath::Auto => data_bind,
    };
    let tunnel_allowed = args.data_path == ReceiveDataPath::Ssh
        || (args.data_path == ReceiveDataPath::Auto && protocol != Protocol::Quic);
    let ssh_carriers = if tunnel_allowed {
        resolved_ssh_carriers
    } else {
        0
    };
    Ok(ReceivePlan {
        transport,
        bind_addr,
        quic_bind_addr: data_bind,
        tunnel_allowed,
        ssh_carriers,
    })
}

fn forward_target_host(bind_addr: Option<IpAddr>) -> String {
    match bind_addr {
        None => "127.0.0.1".into(),
        Some(IpAddr::V4(ip)) if ip.is_unspecified() => "127.0.0.1".into(),
        Some(IpAddr::V6(ip)) if ip.is_unspecified() => "::1".into(),
        Some(ip) => ip.to_string(),
    }
}

fn build_server_args(args: &ReceiveArgs, transport: ServerTransport) -> ServerArgs {
    ServerArgs {
        stdio: false,
        control_socket: None,
        start: false,
        stop: false,
        attach: false,
        transport,
        checkpoint_bytes: args.checkpoint_bytes,
        checkpoint_interval: args.checkpoint_interval,
        idle_timeout: args.idle_timeout,
        port_range: args.port_range.clone(),
        quic_connections: args.quic_connections,
        quic_udp_buffer: args.quic_udp_buffer,
        tcp_socket_buffer: args.tcp_socket_buffer,
        write_mode: args.write_mode,
        verbose: args.verbose,
    }
}

fn pick_remote_forward_port_seed(attempt: u32, salt: u64) -> u16 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ (attempt as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15)
        ^ salt.wrapping_mul(0xd6e8_feb8_6659_fd93);
    value ^= value >> 33;
    value = value.wrapping_mul(0xff51_afd7_ed55_8ccd);
    value ^= value >> 33;
    (REMOTE_FORWARD_PORT_START + value % REMOTE_FORWARD_PORT_SPAN) as u16
}

fn pick_unique_remote_forward_port(attempt: u32, used: &mut Vec<u16>) -> u16 {
    let mut salt = 0u64;
    loop {
        let port = pick_remote_forward_port_seed(attempt, salt);
        if !used.contains(&port) {
            used.push(port);
            return port;
        }
        salt = salt.wrapping_add(1);
    }
}

fn start_extra_carriers(
    ssh: &str,
    target: &str,
    local_host: &str,
    local_port: u16,
    extra_count: usize,
    used_ports: &mut Vec<u16>,
) -> Vec<ReverseCarrier> {
    let mut carriers = Vec::with_capacity(extra_count);
    for slot in 0..extra_count {
        let mut started = None;
        for attempt in 1..=RECEIVE_FORWARD_ATTEMPTS {
            let remote_port = pick_unique_remote_forward_port(attempt as u32, used_ports);
            let spec = reverse_tunnel_forward_spec_to(local_host, remote_port, local_port);
            let mut command = reverse_carrier_command(ssh, target, &spec);
            configure_pdeathsig(&mut command);
            let mut child = match command.spawn() {
                Ok(child) => child,
                Err(err) => {
                    tracing::warn!(
                        carrier = slot + 2,
                        attempt,
                        error = %err,
                        "failed to spawn extra SSH reverse carrier; continuing with established carriers"
                    );
                    break;
                }
            };
            match wait_extra_carrier_startup(&mut child, EXTRA_CARRIER_STARTUP_GRACE) {
                Ok(()) => {
                    started = Some(ReverseCarrier {
                        child,
                        remote_port,
                        exited: false,
                    });
                    break;
                }
                Err(reason) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    tracing::warn!(
                        carrier = slot + 2,
                        attempt,
                        remote_port,
                        reason = %reason,
                        "extra SSH reverse carrier failed during startup; retrying with a new remote port"
                    );
                }
            }
        }
        match started {
            Some(carrier) => carriers.push(carrier),
            None => {
                tracing::warn!(
                    requested = extra_count + 1,
                    established = carriers.len() + 1,
                    "extra SSH reverse carrier unavailable; continuing with established carriers"
                );
                break;
            }
        }
    }
    carriers
}

fn wait_extra_carrier_startup(
    child: &mut Child,
    grace: Duration,
) -> std::result::Result<(), String> {
    let deadline = Instant::now() + grace;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Err(format!("exited with {status}")),
            Ok(None) => {
                if Instant::now() >= deadline {
                    return Ok(());
                }
                thread::sleep(EXTRA_CARRIER_POLL_INTERVAL);
            }
            Err(err) => return Err(format!("check process: {err}")),
        }
    }
}

fn spawn_stderr_forwarder(
    stderr: ChildStderr,
) -> (Option<thread::JoinHandle<()>>, Arc<AtomicBool>) {
    let forward_failed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&forward_failed);
    let handle = thread::Builder::new()
        .name("qsync-receive-stderr".into())
        .spawn(move || {
            let mut reader = BufReader::new(stderr);
            let mut buf = Vec::new();
            let mut out = std::io::stderr();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) => break,
                    Ok(_) => {
                        let text = String::from_utf8_lossy(&buf);
                        if text.contains("remote port forwarding failed")
                            || text.contains("cannot listen to port")
                        {
                            flag.store(true, Ordering::SeqCst);
                        }
                        let _ = out.write_all(&buf);
                        let _ = out.flush();
                    }
                    Err(_) => break,
                }
            }
        })
        .ok();
    (handle, forward_failed)
}

fn join_stderr(handle: Option<thread::JoinHandle<()>>) {
    if let Some(handle) = handle {
        let _ = handle.join();
    }
}

fn wait_child_status(child: &mut Child, timeout: Duration) -> Option<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Some(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return None;
                }
                thread::sleep(Duration::from_millis(20));
            }
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

fn annotate_forward_error(err: QsyncError) -> QsyncError {
    const HINT: &str = "SSH reverse data tunnel failed; check AllowTcpForwarding and PermitListen on the source sshd, the source forwarded port range, and --remote-bin";
    match err {
        QsyncError::DataConnection(message) if !message.contains("AllowTcpForwarding") => {
            QsyncError::DataConnection(format!("{message}; {HINT}"))
        }
        QsyncError::Ssh(message) if !message.contains("AllowTcpForwarding") => {
            QsyncError::Ssh(format!("{message}; {HINT}"))
        }
        other => other,
    }
}

fn annotate_early_error(err: QsyncError, tunnel_enabled: bool) -> QsyncError {
    const TUNNEL_HINT: &str = "remote sender exited before transfer started; check --remote-bin and the remote source path, and AllowTcpForwarding/PermitListen on the source sshd";
    const DIRECT_HINT: &str = "remote sender exited before transfer started; check --remote-bin, the remote source path, and direct reachability (--data-host/--data-bind/firewall)";
    let hint = if tunnel_enabled {
        TUNNEL_HINT
    } else {
        DIRECT_HINT
    };
    match err {
        QsyncError::DataConnection(message) => {
            QsyncError::DataConnection(format!("{message}; {hint}"))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::Cli;
    use clap::Parser;

    fn parse_receive(extra: &[&str]) -> ReceiveArgs {
        let mut args = vec![
            "qsync",
            "receive",
            "user@host:/tmp/src.bin",
            "/tmp/dest.bin",
        ];
        args.extend_from_slice(extra);
        let cli = Cli::try_parse_from(args).unwrap();
        let crate::cli::Command::Receive(args) = cli.command else {
            panic!("expected receive command");
        };
        args
    }

    #[test]
    fn validates_receive_data_path_combinations() {
        let plan = validate_args(&parse_receive(&[])).unwrap();
        assert_eq!(plan.transport, ServerTransport::Tcp);
        assert_eq!(plan.bind_addr, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(plan.tunnel_allowed);
        assert_eq!(plan.ssh_carriers, MAX_SSH_CARRIERS);

        let single = validate_args(&parse_receive(&["--ssh-carriers", "1"])).unwrap();
        assert_eq!(single.ssh_carriers, 1);
        let explicit =
            validate_args(&parse_receive(&["--ssh-carriers", "3", "--parallel", "3"])).unwrap();
        assert_eq!(explicit.ssh_carriers, 3);
        assert!(
            validate_args(&parse_receive(&["--ssh-carriers", "3", "--parallel", "2"])).is_err()
        );
        assert!(
            validate_args(&parse_receive(&[
                "--data-path",
                "direct",
                "--ssh-carriers",
                "3",
                "--parallel",
                "2"
            ]))
            .is_err()
        );
        let direct_carriers = validate_args(&parse_receive(&[
            "--data-path",
            "direct",
            "--protocol",
            "tcp",
            "--ssh-carriers",
            "2",
            "--parallel",
            "2",
        ]))
        .unwrap();
        assert_eq!(direct_carriers.ssh_carriers, 0);

        assert!(validate_args(&parse_receive(&["--protocol", "quic"])).is_err());
        assert!(validate_args(&parse_receive(&["--data-bind", "127.0.0.1"])).is_err());
        assert!(validate_args(&parse_receive(&["--data-host", "127.0.0.1"])).is_err());
        assert!(
            validate_args(&parse_receive(&[
                "--data-path",
                "direct",
                "--data-bind",
                "not-an-ip",
            ]))
            .is_err()
        );
        assert!(
            validate_args(&parse_receive(&[
                "--data-path",
                "direct",
                "--protocol",
                "quic",
                "--parallel",
                "1",
                "--quic-connections",
                "2",
            ]))
            .is_err()
        );
        assert!(
            validate_args(&parse_receive(&[
                "--data-path",
                "direct",
                "--protocol",
                "quic",
                "--parallel",
                "2",
                "--quic-connections",
                "2",
                "--port-range",
                "41000-41000",
            ]))
            .is_err()
        );
        assert!(
            validate_args(&parse_receive(&[
                "--data-path",
                "auto",
                "--protocol",
                "tcp",
                "--port-range",
                "bad",
            ]))
            .is_err()
        );

        let direct_quic = validate_args(&parse_receive(&[
            "--data-path",
            "direct",
            "--protocol",
            "quic",
            "--data-bind",
            "127.0.0.1",
        ]))
        .unwrap();
        assert_eq!(direct_quic.transport, ServerTransport::Quic);
        assert_eq!(direct_quic.bind_addr, Some(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(!direct_quic.tunnel_allowed);
        assert_eq!(direct_quic.ssh_carriers, 0);

        let auto_quic = validate_args(&parse_receive(&[
            "--data-path",
            "auto",
            "--protocol",
            "quic",
        ]))
        .unwrap();
        assert_eq!(auto_quic.transport, ServerTransport::Quic);
        assert!(!auto_quic.tunnel_allowed);
        assert_eq!(auto_quic.ssh_carriers, 0);

        let auto_auto = validate_args(&parse_receive(&[
            "--data-path",
            "auto",
            "--protocol",
            "auto",
        ]))
        .unwrap();
        assert_eq!(auto_auto.transport, ServerTransport::Both);
        assert!(auto_auto.tunnel_allowed);
        assert_eq!(auto_auto.bind_addr, None);
        assert_eq!(auto_auto.ssh_carriers, MAX_SSH_CARRIERS);
    }

    #[test]
    fn forward_target_host_handles_wildcard_and_specific_binds() {
        assert_eq!(forward_target_host(None), "127.0.0.1");
        assert_eq!(
            forward_target_host(Some(IpAddr::V4(Ipv4Addr::UNSPECIFIED))),
            "127.0.0.1"
        );
        assert_eq!(
            forward_target_host(Some("::".parse::<IpAddr>().unwrap())),
            "::1"
        );
        assert_eq!(
            forward_target_host(Some("10.0.0.5".parse().unwrap())),
            "10.0.0.5"
        );
    }

    #[test]
    fn remote_forward_port_is_in_high_range() {
        for attempt in 1..=8 {
            let port = pick_remote_forward_port_seed(attempt, 0);
            assert!(
                (REMOTE_FORWARD_PORT_START as u16
                    ..REMOTE_FORWARD_PORT_START as u16 + REMOTE_FORWARD_PORT_SPAN as u16)
                    .contains(&port),
                "port {port}"
            );
        }
    }
}
