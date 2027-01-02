//! Remote target parsing and the remote server command line.
//!
//! Destination paths are never interpolated into the remote shell command;
//! the remote binary, port range, and server-side tuning values are
//! shell-escaped arguments.

use std::net::{Ipv4Addr, TcpListener};
use std::process::{Child, Command, Stdio};
use std::time::Duration;

use qsync_core::{QsyncError, Result};

use crate::cli::{ReceiveDataPath, ServerTransport, WriteMode};

/// Build an SSH command with the options shared by the control channel and
/// the data tunnel.
pub fn base_ssh_command(ssh: &str) -> Command {
    let mut command = Command::new(ssh);
    command
        .arg("-o")
        .arg("BatchMode=yes")
        // Keep idle SSH connections alive during slow data phases; NAT and
        // firewall idle timeouts otherwise close them before finish.
        .arg("-o")
        .arg("ServerAliveInterval=15")
        .arg("-o")
        .arg("ServerAliveCountMax=4");
    command
}

/// Local port forward specification for OpenSSH `-L`.
pub fn tunnel_forward_spec(local_port: u16, remote_port: u16) -> String {
    format!("127.0.0.1:{local_port}:127.0.0.1:{remote_port}")
}

/// Remote port forward specification for OpenSSH `-R`: listen on the source
/// host's loopback and forward to the receiver's loopback data listener.
pub fn reverse_tunnel_forward_spec(remote_port: u16, local_port: u16) -> String {
    reverse_tunnel_forward_spec_to("127.0.0.1", remote_port, local_port)
}

/// Like `reverse_tunnel_forward_spec` with an explicit receiver target host.
/// IPv6 hosts are bracketed for OpenSSH's `-R` destination syntax.
pub fn reverse_tunnel_forward_spec_to(
    local_host: &str,
    remote_port: u16,
    local_port: u16,
) -> String {
    let host = if local_host.contains(':') && !local_host.starts_with('[') {
        format!("[{local_host}]")
    } else {
        local_host.to_string()
    };
    format!("127.0.0.1:{remote_port}:{host}:{local_port}")
}

fn reverse_tunnel_command_with_spec(
    ssh: &str,
    target: &str,
    forward_spec: &str,
    require_forward_success: bool,
    remote_command: &str,
) -> Command {
    let mut command = base_ssh_command(ssh);
    command.arg("-o").arg("Compression=no");
    if require_forward_success {
        command.arg("-o").arg("ExitOnForwardFailure=yes");
    }
    command
        .arg("-R")
        .arg(forward_spec)
        .arg("--")
        .arg(target)
        .arg(remote_command);
    command
}

/// Build the single SSH command used by `qsync receive`: it carries the
/// JSON Lines control channel on stdio and the reverse TCP data forward.
pub fn reverse_tunnel_command(
    ssh: &str,
    target: &str,
    remote_port: u16,
    local_port: u16,
    remote_command: &str,
) -> Command {
    reverse_tunnel_command_with_spec(
        ssh,
        target,
        &reverse_tunnel_forward_spec(remote_port, local_port),
        true,
        remote_command,
    )
}

/// Build the SSH command for `receive --data-path auto`: the reverse forward
/// is best-effort; `ExitOnForwardFailure` is omitted so a direct connection
/// can still succeed when the source sshd disallows remote forwarding.
pub fn receive_auto_tunnel_command(
    ssh: &str,
    target: &str,
    forward_spec: &str,
    remote_command: &str,
) -> Command {
    reverse_tunnel_command_with_spec(ssh, target, forward_spec, false, remote_command)
}

/// Build an additional `ssh -N -R` command for a receive reverse SSH data
/// carrier. The connection has no remote command and is independent from the
/// primary control SSH session, so the source sshd runs a separate process.
pub fn reverse_carrier_command(ssh: &str, target: &str, forward_spec: &str) -> Command {
    let mut command = base_ssh_command(ssh);
    command
        .arg("-o")
        .arg("Compression=no")
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-N")
        .arg("-R")
        .arg(forward_spec)
        .arg("--")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    command
}

/// Build the SSH control command for `receive --data-path direct`: no
/// reverse forwarding is requested, so the source sshd does not need
/// `AllowTcpForwarding`.
pub fn receive_direct_command(ssh: &str, target: &str, remote_command: &str) -> Command {
    let mut command = base_ssh_command(ssh);
    command
        .arg("-o")
        .arg("Compression=no")
        .arg("--")
        .arg(target)
        .arg(remote_command);
    command
}

/// Set `PR_SET_PDEATHSIG=SIGTERM` on Linux children so an abnormal parent
/// exit does not leave SSH tunnel or receive processes behind.
pub fn configure_pdeathsig(command: &mut Command) {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::process::CommandExt;

        let parent = unsafe { libc::getpid() };
        // SAFETY: the pre-exec hook only calls async-signal-safe libc
        // functions and runs before exec in the child process.
        unsafe {
            command.pre_exec(move || {
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGTERM) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                if libc::getppid() != parent {
                    return Err(std::io::Error::other(
                        "parent exited before SSH child started",
                    ));
                }
                Ok(())
            });
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = command;
    }
}

/// Build the `ssh -N -L` command that forwards all data connections over the
/// same SSH target as the control channel. Compression is disabled so user
/// SSH config cannot spend CPU on incompressible transfer data.
pub fn tunnel_command(ssh: &str, target: &str, local_port: u16, remote_port: u16) -> Command {
    let mut command = base_ssh_command(ssh);
    command
        .arg("-o")
        .arg("Compression=no")
        .arg("-o")
        .arg("ExitOnForwardFailure=yes")
        .arg("-N")
        .arg("-L")
        .arg(tunnel_forward_spec(local_port, remote_port))
        .arg("--")
        .arg(target)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit());
    command
}

/// Reserve an ephemeral loopback port for the SSH tunnel listener.
pub fn allocate_local_port() -> Result<u16> {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|err| {
        QsyncError::DataConnection(format!("allocate local SSH data tunnel port: {err}"))
    })?;
    listener
        .local_addr()
        .map(|address| address.port())
        .map_err(|err| {
            QsyncError::DataConnection(format!("read local SSH data tunnel port: {err}"))
        })
}

/// Running `ssh -N -L` process. Dropping it kills and reaps the process so
/// normal exits, errors and early cancellation leave no orphan tunnel.
pub struct SshTunnel {
    child: Child,
    local_port: u16,
    exited: bool,
    exit_description: Option<String>,
}

impl SshTunnel {
    pub fn spawn(ssh: &str, target: &str, remote_port: u16) -> Result<Self> {
        let local_port = allocate_local_port()?;
        let mut command = tunnel_command(ssh, target, local_port, remote_port);
        configure_pdeathsig(&mut command);
        let child = command
            .spawn()
            .map_err(|err| QsyncError::Ssh(format!("spawn {ssh} for SSH data tunnel: {err}")))?;
        Ok(Self {
            child,
            local_port,
            exited: false,
            exit_description: None,
        })
    }

    pub fn local_port(&self) -> u16 {
        self.local_port
    }

    /// Check whether the tunnel process is still running. Returns the exit
    /// description once the process has exited.
    pub fn poll_exit(&mut self) -> Result<Option<String>> {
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
}

impl Drop for SshTunnel {
    fn drop(&mut self) {
        if !self.exited {
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.exited = true;
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSpec {
    /// Target passed to ssh, including `user@` and IPv6 brackets.
    pub ssh_target: String,
    /// Host used for the TCP data connection, without brackets.
    pub connect_host: String,
    /// Remote destination path.
    pub path: String,
}

pub fn parse_destination(input: &str) -> Result<RemoteSpec> {
    let mut in_brackets = false;
    let mut separator = None;
    for (index, ch) in input.char_indices() {
        match ch {
            '[' => in_brackets = true,
            ']' => in_brackets = false,
            ':' if !in_brackets => {
                separator = Some(index);
                break;
            }
            _ => {}
        }
    }
    let separator =
        separator.ok_or_else(|| QsyncError::Config("destination must be user@host:path".into()))?;
    let target = &input[..separator];
    let path = &input[separator + 1..];
    if target.is_empty() {
        return Err(QsyncError::Config("destination host is empty".into()));
    }
    if path.is_empty() {
        return Err(QsyncError::Config("destination path is empty".into()));
    }
    if path.ends_with('/') {
        return Err(QsyncError::Config(
            "destination must name a file, not a directory".into(),
        ));
    }

    let (user, host) = match target.rsplit_once('@') {
        Some((user, host)) => (Some(user), host),
        None => (None, target),
    };
    if user.is_some_and(str::is_empty) {
        return Err(QsyncError::Config("destination user is empty".into()));
    }
    if host.is_empty() {
        return Err(QsyncError::Config("destination host is empty".into()));
    }
    let connect_host = if let Some(inner) = host.strip_prefix('[') {
        let inner = inner
            .strip_suffix(']')
            .ok_or_else(|| QsyncError::Config("unterminated IPv6 bracket".into()))?;
        if inner.is_empty() {
            return Err(QsyncError::Config("destination host is empty".into()));
        }
        inner
    } else {
        if host.contains(']') {
            return Err(QsyncError::Config("unmatched IPv6 bracket".into()));
        }
        host
    };

    Ok(RemoteSpec {
        ssh_target: target.to_string(),
        connect_host: connect_host.to_string(),
        path: path.to_string(),
    })
}

pub fn shell_escape(value: &str) -> String {
    let mut escaped = String::with_capacity(value.len() + 2);
    escaped.push('\'');
    for ch in value.chars() {
        if ch == '\'' {
            escaped.push_str("'\\''");
        } else {
            escaped.push(ch);
        }
    }
    escaped.push('\'');
    escaped
}

#[derive(Debug, Clone, Copy)]
pub struct RemoteServerOptions<'a> {
    pub remote_bin: &'a str,
    pub transport: ServerTransport,
    pub port_range: Option<&'a str>,
    pub quic_connections: usize,
    pub quic_udp_buffer: u64,
    pub tcp_socket_buffer: Option<u64>,
    pub write_mode: WriteMode,
    pub verbose: bool,
    pub checkpoint_bytes: u64,
    pub checkpoint_interval: Duration,
    pub idle_timeout: Duration,
}

pub fn remote_command(options: RemoteServerOptions<'_>) -> String {
    let mut command = format!("{} server --stdio", shell_escape(options.remote_bin));
    command.push_str(" --transport ");
    command.push_str(match options.transport {
        ServerTransport::Tcp => "tcp",
        ServerTransport::Quic => "quic",
        ServerTransport::Both => "both",
    });
    if options.verbose {
        command.push_str(" --verbose");
    }
    if let Some(range) = options.port_range {
        command.push_str(" --port-range ");
        command.push_str(&shell_escape(range));
    }
    command.push_str(" --quic-connections ");
    command.push_str(&shell_escape(&options.quic_connections.to_string()));
    command.push_str(" --quic-udp-buffer ");
    command.push_str(&shell_escape(&format!("{}B", options.quic_udp_buffer)));
    if let Some(size) = options.tcp_socket_buffer {
        command.push_str(" --tcp-socket-buffer ");
        command.push_str(&shell_escape(&format!("{size}B")));
    }
    if options.write_mode == WriteMode::Direct {
        command.push_str(" --write-mode direct");
    }
    command.push_str(" --checkpoint-bytes ");
    command.push_str(&shell_escape(&format!("{}B", options.checkpoint_bytes)));
    command.push_str(" --checkpoint-interval ");
    command.push_str(&shell_escape(&format_duration(options.checkpoint_interval)));
    command.push_str(" --idle-timeout ");
    command.push_str(&shell_escape(&format_duration(options.idle_timeout)));
    command
}

/// Build the remote command that relays control messages from SSH stdio to a
/// persistent server's local Unix socket.
pub fn remote_attach_command(remote_bin: &str, socket: &str) -> String {
    format!(
        "{} server --attach --control-socket {}",
        shell_escape(remote_bin),
        shell_escape(socket)
    )
}

/// Options for the hidden remote `qsync sender --stdio` started by
/// `qsync receive`.
#[derive(Debug, Clone, Copy)]
pub struct RemoteSenderOptions<'a> {
    pub remote_bin: &'a str,
    pub source: &'a str,
    pub remote_forward_ports: &'a [u16],
    pub data_path: ReceiveDataPath,
    pub protocol: &'a str,
    pub data_host: Option<&'a str>,
    pub quic_connections: usize,
    pub quic_udp_buffer: u64,
    pub tcp_socket_buffer: Option<u64>,
    pub parallel: usize,
    pub chunk_size: Option<u32>,
    pub inflight_chunks: Option<usize>,
    pub bw_limit: Option<u64>,
    pub memory_limit: &'a str,
    pub connect_timeout: Duration,
    pub idle_timeout: Duration,
    pub verbose: bool,
}

pub fn remote_sender_command(options: RemoteSenderOptions<'_>) -> String {
    let mut command = format!(
        "{} sender --stdio --source {}",
        shell_escape(options.remote_bin),
        shell_escape(options.source)
    );
    for port in options.remote_forward_ports {
        command.push_str(" --connect ");
        command.push_str(&shell_escape(&format!("127.0.0.1:{port}")));
    }
    if options.data_path != ReceiveDataPath::Ssh {
        command.push_str(" --data-path ");
        command.push_str(&shell_escape(options.data_path.as_str()));
    }
    if options.protocol != "auto" {
        command.push_str(" --protocol ");
        command.push_str(&shell_escape(options.protocol));
    }
    if let Some(host) = options.data_host {
        command.push_str(" --data-host ");
        command.push_str(&shell_escape(host));
    }
    if options.quic_connections != 1 {
        command.push_str(" --quic-connections ");
        command.push_str(&shell_escape(&options.quic_connections.to_string()));
    }
    if options.quic_udp_buffer != 64 * 1024 * 1024 {
        command.push_str(" --quic-udp-buffer ");
        command.push_str(&shell_escape(&format!("{}B", options.quic_udp_buffer)));
    }
    if let Some(buffer) = options.tcp_socket_buffer {
        command.push_str(" --tcp-socket-buffer ");
        command.push_str(&shell_escape(&format!("{buffer}B")));
    }
    command.push_str(" --parallel ");
    command.push_str(&shell_escape(&options.parallel.to_string()));
    if let Some(chunk_size) = options.chunk_size {
        command.push_str(" --chunk-size ");
        command.push_str(&shell_escape(&format!("{chunk_size}B")));
    }
    if let Some(inflight) = options.inflight_chunks {
        command.push_str(" --inflight-chunks ");
        command.push_str(&shell_escape(&inflight.to_string()));
    }
    if let Some(limit) = options.bw_limit {
        command.push_str(" --bw-limit ");
        command.push_str(&shell_escape(&format!("{limit}B")));
    }
    command.push_str(" --memory-limit ");
    command.push_str(&shell_escape(options.memory_limit));
    command.push_str(" --connect-timeout ");
    command.push_str(&shell_escape(&format_duration(options.connect_timeout)));
    if options.idle_timeout != Duration::from_secs(60) {
        command.push_str(" --idle-timeout ");
        command.push_str(&shell_escape(&format_duration(options.idle_timeout)));
    }
    if options.verbose {
        command.push_str(" --verbose");
    }
    command
}

fn format_duration(duration: Duration) -> String {
    format!("{}ms", duration.as_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ipv4_and_optional_user() {
        let spec = parse_destination("alice@example.com:/tmp/out.bin").unwrap();
        assert_eq!(spec.ssh_target, "alice@example.com");
        assert_eq!(spec.connect_host, "example.com");
        assert_eq!(spec.path, "/tmp/out.bin");

        let spec = parse_destination("example.com:out.bin").unwrap();
        assert_eq!(spec.ssh_target, "example.com");
        assert_eq!(spec.path, "out.bin");
    }

    #[test]
    fn parses_ipv6_and_colons_in_path() {
        let spec = parse_destination("alice@[2001:db8::1]:/tmp/a:b.bin").unwrap();
        assert_eq!(spec.ssh_target, "alice@[2001:db8::1]");
        assert_eq!(spec.connect_host, "2001:db8::1");
        assert_eq!(spec.path, "/tmp/a:b.bin");
    }

    #[test]
    fn rejects_bad_destinations() {
        assert!(parse_destination("host").is_err());
        assert!(parse_destination("host:").is_err());
        assert!(parse_destination("host:/tmp/").is_err());
        assert!(parse_destination("@host:/tmp/x").is_err());
        assert!(parse_destination("user@[::1:/tmp/x").is_err());
    }

    #[test]
    fn shell_escaping_handles_quotes() {
        assert_eq!(shell_escape("qsync"), "'qsync'");
        assert_eq!(shell_escape("a'b"), "'a'\\''b'");
    }

    #[test]
    fn builds_remote_command_with_escaped_options() {
        let command = remote_command(RemoteServerOptions {
            remote_bin: "/opt/q sync/qsync",
            transport: ServerTransport::Tcp,
            port_range: Some("41000-41010"),
            quic_connections: 1,
            quic_udp_buffer: 64 * 1024 * 1024,
            tcp_socket_buffer: Some(32 * 1024 * 1024),
            write_mode: WriteMode::Buffered,
            verbose: true,
            checkpoint_bytes: 256 * 1024 * 1024,
            checkpoint_interval: Duration::from_secs(2),
            idle_timeout: Duration::from_millis(1500),
        });
        assert_eq!(
            command,
            "'/opt/q sync/qsync' server --stdio --transport tcp --verbose --port-range '41000-41010' --quic-connections '1' --quic-udp-buffer '67108864B' --tcp-socket-buffer '33554432B' --checkpoint-bytes '268435456B' --checkpoint-interval '2000ms' --idle-timeout '1500ms'"
        );
    }

    #[test]
    fn builds_remote_attach_command_with_escaped_socket() {
        assert_eq!(
            remote_attach_command("/opt/q sync/qsync", "/run/q sync.sock"),
            "'/opt/q sync/qsync' server --attach --control-socket '/run/q sync.sock'"
        );
    }

    #[test]
    fn builds_minimal_remote_command() {
        let command = remote_command(RemoteServerOptions {
            remote_bin: "qsync",
            transport: ServerTransport::Quic,
            port_range: None,
            quic_connections: 4,
            quic_udp_buffer: 128 * 1024 * 1024,
            tcp_socket_buffer: None,
            write_mode: WriteMode::Buffered,
            verbose: false,
            checkpoint_bytes: 1024,
            checkpoint_interval: Duration::from_millis(250),
            idle_timeout: Duration::from_secs(60),
        });
        assert_eq!(
            command,
            "'qsync' server --stdio --transport quic --quic-connections '4' --quic-udp-buffer '134217728B' --checkpoint-bytes '1024B' --checkpoint-interval '250ms' --idle-timeout '60000ms'"
        );
    }

    #[test]
    fn builds_remote_command_with_direct_write_mode() {
        let command = remote_command(RemoteServerOptions {
            remote_bin: "qsync",
            transport: ServerTransport::Tcp,
            port_range: None,
            quic_connections: 1,
            quic_udp_buffer: 64 * 1024 * 1024,
            tcp_socket_buffer: None,
            write_mode: WriteMode::Direct,
            verbose: false,
            checkpoint_bytes: 1024,
            checkpoint_interval: Duration::from_millis(250),
            idle_timeout: Duration::from_secs(60),
        });
        assert!(command.contains("--write-mode direct"), "command={command}");
        assert!(
            command.ends_with("--idle-timeout '60000ms'"),
            "command={command}"
        );
    }

    #[test]
    fn builds_both_transport_command() {
        let command = remote_command(RemoteServerOptions {
            remote_bin: "qsync",
            transport: ServerTransport::Both,
            port_range: None,
            quic_connections: 2,
            quic_udp_buffer: 64 * 1024 * 1024,
            tcp_socket_buffer: None,
            write_mode: WriteMode::Buffered,
            verbose: false,
            checkpoint_bytes: 1024,
            checkpoint_interval: Duration::from_millis(250),
            idle_timeout: Duration::from_secs(60),
        });
        assert!(command.contains("--transport both"), "{command}");
        assert!(command.contains("--quic-connections '2'"), "{command}");
    }

    fn command_args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn builds_ssh_tunnel_command() {
        let command = tunnel_command("ssh", "alice@example.com", 54321, 41000);
        assert_eq!(
            command_args(&command),
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=4",
                "-o",
                "Compression=no",
                "-o",
                "ExitOnForwardFailure=yes",
                "-N",
                "-L",
                "127.0.0.1:54321:127.0.0.1:41000",
                "--",
                "alice@example.com",
            ]
        );
        assert_eq!(
            tunnel_forward_spec(54321, 41000),
            "127.0.0.1:54321:127.0.0.1:41000"
        );
    }

    #[test]
    fn allocates_nonzero_tunnel_port() {
        let port = allocate_local_port().unwrap();
        assert_ne!(port, 0);
    }

    #[test]
    fn tunnel_spawn_failure_is_ssh_error_with_context() {
        let missing = "/nonexistent/qsync-ssh-for-test";
        let err = match SshTunnel::spawn(missing, "host", 1234) {
            Ok(_) => panic!("spawn unexpectedly succeeded"),
            Err(err) => err,
        };
        assert_eq!(err.exit_code(), 3);
        let text = err.to_string();
        assert!(text.contains("SSH data tunnel"), "{text}");
    }

    #[test]
    fn builds_reverse_tunnel_command() {
        let command = reverse_tunnel_command(
            "ssh",
            "alice@example.com",
            41000,
            54321,
            "'qsync' sender --stdio",
        );
        assert_eq!(
            command_args(&command),
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=4",
                "-o",
                "Compression=no",
                "-o",
                "ExitOnForwardFailure=yes",
                "-R",
                "127.0.0.1:41000:127.0.0.1:54321",
                "--",
                "alice@example.com",
                "'qsync' sender --stdio",
            ]
        );
        assert_eq!(
            reverse_tunnel_forward_spec(41000, 54321),
            "127.0.0.1:41000:127.0.0.1:54321"
        );
    }

    #[test]
    fn builds_remote_sender_command_with_escaped_options() {
        let command = remote_sender_command(RemoteSenderOptions {
            remote_bin: "/opt/q sync/qsync",
            source: "/tmp/a'b.bin",
            remote_forward_ports: &[41000],
            data_path: ReceiveDataPath::Ssh,
            protocol: "auto",
            data_host: None,
            quic_connections: 1,
            quic_udp_buffer: 64 * 1024 * 1024,
            tcp_socket_buffer: None,
            parallel: 4,
            chunk_size: Some(8 * 1024 * 1024),
            inflight_chunks: Some(2),
            bw_limit: Some(100 * 1024 * 1024),
            memory_limit: "512M",
            connect_timeout: Duration::from_secs(3),
            idle_timeout: Duration::from_secs(60),
            verbose: true,
        });
        assert_eq!(
            command,
            "'/opt/q sync/qsync' sender --stdio --source '/tmp/a'\\''b.bin' --connect '127.0.0.1:41000' --parallel '4' --chunk-size '8388608B' --inflight-chunks '2' --bw-limit '104857600B' --memory-limit '512M' --connect-timeout '3000ms' --verbose"
        );
    }

    #[test]
    fn remote_sender_command_omits_bw_limit_when_unset() {
        let command = remote_sender_command(RemoteSenderOptions {
            remote_bin: "qsync",
            source: "/tmp/a.bin",
            remote_forward_ports: &[41000],
            data_path: ReceiveDataPath::Ssh,
            protocol: "auto",
            data_host: None,
            quic_connections: 1,
            quic_udp_buffer: 64 * 1024 * 1024,
            tcp_socket_buffer: None,
            parallel: 2,
            chunk_size: None,
            inflight_chunks: None,
            bw_limit: None,
            memory_limit: "auto",
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(60),
            verbose: false,
        });
        assert!(!command.contains("--bw-limit"), "{command}");
    }

    #[test]
    fn builds_extra_reverse_carrier_command() {
        let command = reverse_carrier_command(
            "ssh",
            "alice@example.com",
            &reverse_tunnel_forward_spec_to("10.0.0.5", 41001, 54321),
        );
        assert_eq!(
            command_args(&command),
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=4",
                "-o",
                "Compression=no",
                "-o",
                "ExitOnForwardFailure=yes",
                "-N",
                "-R",
                "127.0.0.1:41001:10.0.0.5:54321",
                "--",
                "alice@example.com",
            ]
        );
    }

    #[test]
    fn remote_sender_command_repeats_connect_endpoints() {
        let command = remote_sender_command(RemoteSenderOptions {
            remote_bin: "qsync",
            source: "/tmp/a.bin",
            remote_forward_ports: &[41000, 41001, 41002],
            data_path: ReceiveDataPath::Ssh,
            protocol: "auto",
            data_host: None,
            quic_connections: 1,
            quic_udp_buffer: 64 * 1024 * 1024,
            tcp_socket_buffer: None,
            parallel: 6,
            chunk_size: None,
            inflight_chunks: None,
            bw_limit: None,
            memory_limit: "auto",
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(60),
            verbose: false,
        });
        assert_eq!(
            command.matches(" --connect '127.0.0.1:").count(),
            3,
            "{command}"
        );
        assert!(command.contains(" --connect '127.0.0.1:41000' --connect '127.0.0.1:41001' --connect '127.0.0.1:41002' --parallel"), "{command}");
    }

    #[test]
    fn builds_direct_and_auto_receive_commands() {
        let direct = receive_direct_command("ssh", "alice@example.com", "'qsync' sender --stdio");
        assert_eq!(
            command_args(&direct),
            vec![
                "-o",
                "BatchMode=yes",
                "-o",
                "ServerAliveInterval=15",
                "-o",
                "ServerAliveCountMax=4",
                "-o",
                "Compression=no",
                "--",
                "alice@example.com",
                "'qsync' sender --stdio",
            ]
        );
        let auto = receive_auto_tunnel_command(
            "ssh",
            "alice@example.com",
            &reverse_tunnel_forward_spec_to("10.0.0.5", 41000, 54321),
            "'qsync' sender --stdio",
        );
        let args = command_args(&auto);
        assert!(!args.iter().any(|arg| arg == "ExitOnForwardFailure=yes"));
        assert!(args.contains(&"127.0.0.1:41000:10.0.0.5:54321".to_string()));
        assert_eq!(
            reverse_tunnel_forward_spec_to("2001:db8::1", 41000, 54321),
            "127.0.0.1:41000:[2001:db8::1]:54321"
        );
    }

    #[test]
    fn builds_direct_remote_sender_command_with_data_options() {
        let command = remote_sender_command(RemoteSenderOptions {
            remote_bin: "qsync",
            source: "/tmp/src.bin",
            remote_forward_ports: &[],
            data_path: ReceiveDataPath::Direct,
            protocol: "quic",
            data_host: Some("192.0.2.10"),
            quic_connections: 2,
            quic_udp_buffer: 32 * 1024 * 1024,
            tcp_socket_buffer: Some(16 * 1024 * 1024),
            parallel: 2,
            chunk_size: None,
            inflight_chunks: None,
            bw_limit: None,
            memory_limit: "auto",
            connect_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(30),
            verbose: false,
        });
        assert!(!command.contains(" --connect '"), "{command}");
        assert!(command.contains("--data-path 'direct'"), "{command}");
        assert!(command.contains("--protocol 'quic'"), "{command}");
        assert!(command.contains("--data-host '192.0.2.10'"), "{command}");
        assert!(command.contains("--quic-connections '2'"), "{command}");
        assert!(
            command.contains("--quic-udp-buffer '33554432B'"),
            "{command}"
        );
        assert!(
            command.contains("--tcp-socket-buffer '16777216B'"),
            "{command}"
        );
        assert!(command.contains("--idle-timeout '30000ms'"), "{command}");
    }
}
