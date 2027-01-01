//! Receiver-initiated SSH pull mode: `qsync receive`.
//!
//! The receiving side initiates SSH to the source host, starts the hidden
//! `qsync sender --stdio` command, and exposes its loopback data listener to
//! the source through the same SSH connection's `-R` reverse forward. Control
//! messages still use JSON Lines over SSH stdio; the data plane is the
//! existing independent TCP frame protocol.

use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStderr, ExitStatus, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qsync_core::config::{
    CHUNK_SIZE_ALIGNMENT, MAX_CHUNK_SIZE, MAX_PARALLEL, MIN_CHUNK_SIZE, MIN_PARALLEL,
};
use qsync_core::{QsyncError, Result};

use crate::cli::{ReceiveArgs, ServerArgs, ServerTransport};
use crate::server::{self, ReceiveOverrides};
use crate::ssh::{
    RemoteSenderOptions, configure_pdeathsig, parse_destination, remote_sender_command,
    reverse_tunnel_command,
};

const RECEIVE_FORWARD_ATTEMPTS: usize = 3;
const SSH_SUCCESS_TIMEOUT: Duration = Duration::from_secs(10);
const SSH_ERROR_TIMEOUT: Duration = Duration::from_secs(2);
const REMOTE_FORWARD_PORT_START: u64 = 20_000;
const REMOTE_FORWARD_PORT_SPAN: u64 = 40_000;

pub fn run(args: ReceiveArgs) -> Result<()> {
    validate_args(&args)?;
    crate::cli::warn_bw_limit_idle(args.bw_limit, args.idle_timeout);
    let remote = parse_destination(&args.source)?;
    let server_args = build_server_args(&args);
    let listener = server::bind_receive_listener()?;
    let local_port = listener
        .local_addr()
        .map_err(|err| QsyncError::DataConnection(format!("get receive listener address: {err}")))?
        .port();

    let mut last_error: Option<QsyncError> = None;
    let mut last_forward_failed = false;
    for attempt in 1..=RECEIVE_FORWARD_ATTEMPTS {
        let remote_port = pick_remote_forward_port(attempt as u32);
        let remote_command = remote_sender_command(RemoteSenderOptions {
            remote_bin: &args.remote_bin,
            source: &remote.path,
            remote_forward_port: remote_port,
            parallel: args.parallel,
            chunk_size: args.chunk_size,
            inflight_chunks: args.inflight_chunks,
            bw_limit: args.bw_limit,
            memory_limit: &args.memory_limit,
            connect_timeout: args.connect_timeout,
            verbose: args.verbose,
        });
        let mut ssh_command = reverse_tunnel_command(
            &args.ssh,
            &remote.ssh_target,
            remote_port,
            local_port,
            &remote_command,
        );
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
        let attempt_listener = match listener.try_clone() {
            Ok(listener) => listener,
            Err(err) => {
                drop(output);
                let _ = wait_child_status(&mut child, SSH_ERROR_TIMEOUT);
                join_stderr(stderr_handle);
                return Err(QsyncError::DataConnection(format!(
                    "clone receive data listener: {err}"
                )));
            }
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
            attempt_listener,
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
                        remote_port,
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
                    annotate_early_error(err)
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

fn validate_args(args: &ReceiveArgs) -> Result<()> {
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
    Ok(())
}

fn build_server_args(args: &ReceiveArgs) -> ServerArgs {
    ServerArgs {
        stdio: false,
        control_socket: None,
        start: false,
        stop: false,
        attach: false,
        transport: ServerTransport::Tcp,
        checkpoint_bytes: args.checkpoint_bytes,
        checkpoint_interval: args.checkpoint_interval,
        idle_timeout: args.idle_timeout,
        port_range: None,
        quic_connections: 1,
        quic_udp_buffer: 64 * 1024 * 1024,
        tcp_socket_buffer: None,
        write_mode: args.write_mode,
        verbose: args.verbose,
    }
}

fn pick_remote_forward_port(attempt: u32) -> u16 {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_nanos() as u64)
        .unwrap_or(0);
    let mut value = nanos
        ^ ((std::process::id() as u64) << 32)
        ^ (attempt as u64).wrapping_mul(0x9e37_79b9_7f4a_7c15);
    value ^= value >> 33;
    value = value.wrapping_mul(0xff51_afd7_ed55_8ccd);
    value ^= value >> 33;
    (REMOTE_FORWARD_PORT_START + value % REMOTE_FORWARD_PORT_SPAN) as u16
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

fn annotate_early_error(err: QsyncError) -> QsyncError {
    const HINT: &str = "remote sender exited before transfer started; check --remote-bin and the remote source path, and AllowTcpForwarding/PermitListen on the source sshd";
    match err {
        QsyncError::DataConnection(message) => {
            QsyncError::DataConnection(format!("{message}; {HINT}"))
        }
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remote_forward_port_is_in_high_range() {
        for attempt in 1..=8 {
            let port = pick_remote_forward_port(attempt);
            assert!(
                (REMOTE_FORWARD_PORT_START as u16
                    ..REMOTE_FORWARD_PORT_START as u16 + REMOTE_FORWARD_PORT_SPAN as u16)
                    .contains(&port),
                "port {port}"
            );
        }
    }
}
