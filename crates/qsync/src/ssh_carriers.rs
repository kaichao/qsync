//! Shared SSH carrier process and local endpoint helpers for `qsync send`
//! and `qsync receive`.

use std::net::{Ipv4Addr, SocketAddr, TcpStream};
use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};

use qsync_core::{QsyncError, Result};

use crate::cli::SshCarriers;
use crate::ssh::{
    allocate_local_port, configure_pdeathsig, reverse_carrier_command, tunnel_command,
};

pub(crate) const MAX_SSH_CARRIERS: usize = 3;
pub(crate) const CARRIER_STARTUP_ATTEMPTS: usize = 3;
pub(crate) const CARRIER_STARTUP_GRACE: Duration = Duration::from_millis(300);
pub(crate) const CARRIER_POLL_INTERVAL: Duration = Duration::from_millis(20);
const TUNNEL_CONNECT_RETRY: Duration = Duration::from_millis(50);

pub(crate) fn resolve_ssh_carrier_count(selection: SshCarriers, parallel: usize) -> Result<usize> {
    match selection.fixed_count() {
        Some(count) => {
            if count > parallel {
                return Err(QsyncError::Config(format!(
                    "--ssh-carriers {count} requires --parallel >= {count}"
                )));
            }
            Ok(count)
        }
        None => Ok(parallel.min(MAX_SSH_CARRIERS)),
    }
}

fn allocate_unique_local_port(used_ports: &mut Vec<u16>) -> Result<u16> {
    for _ in 0..16 {
        let port = allocate_local_port()?;
        if !used_ports.contains(&port) {
            used_ports.push(port);
            return Ok(port);
        }
    }
    Err(QsyncError::DataConnection(
        "allocate unique local SSH data tunnel port".into(),
    ))
}

/// One independent SSH data carrier process. Dropping it kills and reaps the
/// process so normal exits, errors and early cancellation leave no orphan
/// tunnel or reverse carrier.
pub(crate) struct SshCarrier {
    child: Child,
    endpoint_port: u16,
    exited: bool,
    exit_description: Option<String>,
}

impl SshCarrier {
    fn from_child(child: Child, endpoint_port: u16) -> Self {
        Self {
            child,
            endpoint_port,
            exited: false,
            exit_description: None,
        }
    }

    pub(crate) fn spawn_local_tunnel(
        ssh: &str,
        target: &str,
        local_port: u16,
        remote_port: u16,
    ) -> Result<Self> {
        let mut command = tunnel_command(ssh, target, local_port, remote_port);
        configure_pdeathsig(&mut command);
        let child = command
            .spawn()
            .map_err(|err| QsyncError::Ssh(format!("spawn {ssh} for SSH data tunnel: {err}")))?;
        Ok(Self::from_child(child, local_port))
    }

    pub(crate) fn spawn_reverse_carrier(
        ssh: &str,
        target: &str,
        forward_spec: &str,
        remote_port: u16,
    ) -> std::io::Result<Self> {
        let mut command = reverse_carrier_command(ssh, target, forward_spec);
        configure_pdeathsig(&mut command);
        command
            .spawn()
            .map(|child| Self::from_child(child, remote_port))
    }

    pub(crate) fn endpoint_port(&self) -> u16 {
        self.endpoint_port
    }

    /// Wait briefly after spawn to detect immediate startup failures such as
    /// auth errors or local/remote port conflicts. A process still running
    /// after `grace` is treated as started; later connect errors are reported
    /// by the caller.
    pub(crate) fn wait_startup(&mut self, grace: Duration) -> std::result::Result<(), String> {
        let deadline = Instant::now() + grace;
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    self.exited = true;
                    return Err(format!("exited with {status}"));
                }
                Ok(None) => {
                    if Instant::now() >= deadline {
                        return Ok(());
                    }
                    thread::sleep(CARRIER_POLL_INTERVAL);
                }
                Err(err) => return Err(format!("check process: {err}")),
            }
        }
    }

    pub(crate) fn poll_exit(&mut self) -> Result<Option<String>> {
        if self.exited {
            return Ok(self.exit_description.clone());
        }
        match self.child.try_wait() {
            Ok(None) => Ok(None),
            Ok(Some(status)) => {
                self.exited = true;
                let description = format!(
                    "SSH data tunnel exited with {status}; check SSH connectivity and AllowTcpForwarding on the remote sshd"
                );
                self.exit_description = Some(description.clone());
                Ok(Some(description))
            }
            Err(err) => Err(QsyncError::DataConnection(format!(
                "check SSH data tunnel: {err}"
            ))),
        }
    }

    fn kill_and_wait(&mut self) {
        if !self.exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.exited = true;
        }
    }
}

impl Drop for SshCarrier {
    fn drop(&mut self) {
        self.kill_and_wait();
    }
}

/// Start up to `carrier_count` independent local `ssh -N -L` tunnels all
/// forwarding to the same remote data port. The first tunnel is required;
/// extra tunnels retry startup failures with fresh local ports and degrade
/// to the established tunnels if they still fail.
pub(crate) fn start_local_tunnels(
    ssh: &str,
    target: &str,
    remote_port: u16,
    carrier_count: usize,
) -> Result<Vec<SshCarrier>> {
    let mut used_ports = Vec::new();
    let mut carriers = Vec::with_capacity(carrier_count);
    for slot in 0..carrier_count {
        let mut started = None;
        let mut last_failure = None;
        for attempt in 1..=CARRIER_STARTUP_ATTEMPTS {
            let local_port = allocate_unique_local_port(&mut used_ports)?;
            let mut carrier = match SshCarrier::spawn_local_tunnel(
                ssh,
                target,
                local_port,
                remote_port,
            ) {
                Ok(carrier) => carrier,
                Err(err) => {
                    if slot == 0 {
                        return Err(err);
                    }
                    tracing::warn!(
                        carrier = slot + 1,
                        attempt,
                        error = %err,
                        "failed to spawn extra SSH data tunnel; continuing with established tunnels"
                    );
                    break;
                }
            };
            match carrier.wait_startup(CARRIER_STARTUP_GRACE) {
                Ok(()) => {
                    tracing::debug!(
                        carrier = slot + 1,
                        local_port,
                        remote_port,
                        "started SSH data tunnel"
                    );
                    started = Some(carrier);
                    break;
                }
                Err(reason) => {
                    last_failure = Some(local_tunnel_startup_error(&reason));
                    tracing::warn!(
                        carrier = slot + 1,
                        attempt,
                        local_port,
                        reason = %reason,
                        "SSH data tunnel failed during startup; retrying with a new local port"
                    );
                }
            }
        }
        match started {
            Some(carrier) => carriers.push(carrier),
            None if slot == 0 => {
                let message =
                    last_failure.unwrap_or_else(|| "SSH data tunnel failed to start".into());
                return Err(QsyncError::DataConnection(message));
            }
            None => {
                tracing::warn!(
                    requested = carrier_count,
                    established = carriers.len(),
                    "extra SSH data tunnel unavailable; continuing with established tunnels"
                );
                break;
            }
        }
    }
    Ok(carriers)
}

fn local_tunnel_startup_error(reason: &str) -> String {
    if let Some(status) = reason.strip_prefix("exited with ") {
        format!(
            "SSH data tunnel exited with {status}; check SSH connectivity and AllowTcpForwarding on the remote sshd"
        )
    } else {
        format!("SSH data tunnel startup failed: {reason}")
    }
}

pub(crate) struct TunnelConnectFailure {
    pub(crate) error: QsyncError,
    pub(crate) established: usize,
    pub(crate) tunnel_exited: bool,
}

pub(crate) fn connect_local_tunnel_streams(
    carriers: &mut [SshCarrier],
    count: usize,
    timeout: Duration,
) -> std::result::Result<Vec<TcpStream>, TunnelConnectFailure> {
    if carriers.is_empty() {
        return Err(TunnelConnectFailure {
            error: QsyncError::DataConnection(
                "no SSH data tunnel available; check SSH connectivity and AllowTcpForwarding on the remote sshd"
                    .into(),
            ),
            established: 0,
            tunnel_exited: false,
        });
    }
    let carrier_count = carriers.len();
    let mut streams = Vec::with_capacity(count);
    for index in 0..count {
        let carrier_index = index % carrier_count;
        let address =
            SocketAddr::from((Ipv4Addr::LOCALHOST, carriers[carrier_index].endpoint_port()));
        let deadline = Instant::now() + timeout;
        let stream = loop {
            match carriers[carrier_index].poll_exit() {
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
                    match carriers[carrier_index].poll_exit() {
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

/// Connect `count` loopback streams round-robin to reverse SSH carrier
/// endpoints passed by `qsync receive` to the hidden sender.
pub(crate) fn connect_loopback_streams(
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_carrier_counts_and_validates_parallel() {
        assert_eq!(resolve_ssh_carrier_count(SshCarriers::Auto, 2).unwrap(), 2);
        assert_eq!(
            resolve_ssh_carrier_count(SshCarriers::Auto, 8).unwrap(),
            MAX_SSH_CARRIERS
        );
        assert_eq!(resolve_ssh_carrier_count(SshCarriers::Three, 3).unwrap(), 3);
        let err = resolve_ssh_carrier_count(SshCarriers::Three, 2).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(
            err.to_string()
                .contains("--ssh-carriers 3 requires --parallel >= 3"),
            "{err}"
        );
    }

    #[test]
    fn tunnel_spawn_failure_is_ssh_error_with_context() {
        let local_port = allocate_local_port().unwrap();
        let missing = "/nonexistent/qsync-ssh-for-test";
        let err = match SshCarrier::spawn_local_tunnel(missing, "host", local_port, 1234) {
            Ok(_) => panic!("spawn unexpectedly succeeded"),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 3);
        let text = err.to_string();
        assert!(text.contains("SSH data tunnel"), "{text}");
    }

    #[test]
    fn local_tunnel_startup_errors_keep_tunnel_hint() {
        let message = local_tunnel_startup_error("exited with exit status: 255");
        assert!(message.contains("SSH data tunnel exited"), "{message}");
        assert!(message.contains("AllowTcpForwarding"), "{message}");
    }
}
