use std::path::PathBuf;
use std::time::Duration;

use clap::{ArgAction, Parser, Subcommand, ValueEnum};

const MIN_INFLIGHT_CHUNKS: usize = 1;
const MAX_INFLIGHT_CHUNKS: usize = 8;

#[derive(Debug, Parser)]
#[command(
    name = "qsync",
    version,
    about = "Single-file, high-throughput, resumable file transfer"
)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Command,
}

// Parsed once per process and never stored in collections; the size gap
// between variants does not matter here.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Send one local file to a remote file.
    Send(SendArgs),
    /// Receive one remote file by starting the sender over SSH.
    Receive(ReceiveArgs),
    /// Internal sender side, started by `qsync receive` over SSH.
    #[command(name = "sender", hide = true)]
    Sender(SenderStdioArgs),
    /// Internal receiver side, started by `qsync send` over SSH.
    Server(ServerArgs),
}

#[derive(Debug, clap::Args)]
pub struct SendArgs {
    /// Local source file.
    pub source: PathBuf,
    /// Remote destination: user@host:/path/file or user@[ipv6]:/path/file.
    pub destination: String,
    /// Number of data connections or total QUIC streams, 1..=32.
    #[arg(long, default_value_t = qsync_core::config::DEFAULT_PARALLEL)]
    pub parallel: usize,
    /// Chunk size, 4..=64 MiB and 1 MiB aligned; default 16 MiB for TCP
    /// and 8 MiB for QUIC.
    #[arg(long, value_parser = parse_chunk_size)]
    pub chunk_size: Option<u32>,
    /// Memory budget: auto or a size such as 512M/2G.
    #[arg(long, default_value = "auto")]
    pub memory_limit: String,
    /// Bytes received before forcing a checkpoint commit.
    #[arg(long, default_value = "16MiB", value_parser = parse_positive_size)]
    pub checkpoint_bytes: u64,
    /// Maximum time between checkpoint commits.
    #[arg(long, default_value = "100ms", value_parser = parse_duration)]
    pub checkpoint_interval: Duration,
    /// Uncommitted chunks allowed per worker, 1..=8; default 2 for TCP
    /// and 1 for QUIC.
    #[arg(long, value_parser = parse_inflight)]
    pub inflight_chunks: Option<usize>,
    /// Timeout for TCP connect and QUIC handshake.
    #[arg(long, default_value = "10s", value_parser = parse_duration)]
    pub connect_timeout: Duration,
    /// Receiver idle timeout before aborting.
    #[arg(long, default_value = "60s", value_parser = parse_duration)]
    pub idle_timeout: Duration,
    /// Aggregate sender bandwidth limit in bytes per second, e.g. 100m or
    /// 500k.
    #[arg(long, value_parser = parse_positive_size)]
    pub bw_limit: Option<u64>,
    /// Server data port range, A-B.
    #[arg(long)]
    pub port_range: Option<String>,
    /// SSH executable.
    #[arg(long, default_value = "ssh")]
    pub ssh: String,
    /// Remote qsync executable.
    #[arg(long, default_value = "qsync")]
    pub remote_bin: String,
    /// Remote Unix socket of a persistent qsync server; send controls the
    /// transfer through SSH using `qsync server --attach`.
    #[arg(long)]
    pub server_socket: Option<String>,
    /// Allow replacing an existing destination or resetting residual state.
    #[arg(long)]
    pub overwrite: bool,
    /// Compute the source BLAKE3-256 while sending; prints "<hex>  <source>"
    /// to stdout.
    #[arg(long)]
    pub blake3: bool,
    /// v0.1 only accepts off.
    #[arg(long, default_value = "off")]
    pub encrypt: String,
    /// Data transport: auto, tcp or quic.
    #[arg(long, default_value = "auto")]
    pub protocol: String,
    /// Data channel path: auto, direct, ssh or socks5.
    #[arg(long, value_enum, default_value = "auto")]
    pub data_path: DataPath,
    /// Number of independent SSH data tunnels: auto (min(3, parallel)), 1, 2
    /// or 3. Only used by --data-path ssh and the auto SSH fallback.
    #[arg(long, default_value = "auto", value_parser = parse_ssh_carriers)]
    pub ssh_carriers: SshCarriers,
    /// SOCKS5 proxy host:port for TCP data connections; requires
    /// --data-path socks5.
    #[arg(long)]
    pub socks5: Option<String>,
    /// SOCKS5 username (RFC 1929); requires --socks5-password.
    #[arg(long)]
    pub socks5_user: Option<String>,
    /// SOCKS5 password (RFC 1929); requires --socks5-user.
    #[arg(long)]
    pub socks5_password: Option<Socks5Password>,
    /// Independent QUIC connections, 1..=16; only used for QUIC.
    #[arg(long, default_value = "1", value_parser = parse_quic_connections)]
    pub quic_connections: usize,
    /// Total QUIC UDP socket buffer budget, split across connections.
    #[arg(long, default_value = "64MiB", value_parser = parse_positive_size)]
    pub quic_udp_buffer: u64,
    /// Per-socket TCP send/receive buffer request (SO_SNDBUF/SO_RCVBUF);
    /// unset keeps OS auto-tuning.
    #[arg(long, value_parser = parse_positive_size)]
    pub tcp_socket_buffer: Option<u64>,
    /// Receiver write mode: buffered or direct (O_DIRECT when supported,
    /// with buffered fallback). With --server-socket, configure the
    /// persistent server at startup instead.
    #[arg(long, value_enum, default_value = "buffered")]
    pub write_mode: WriteMode,
    /// Verbose logs to stderr.
    #[arg(long)]
    pub verbose: bool,
}

/// Parameters for `qsync receive`: pull one remote source file to a local
/// destination over an SSH reverse tunnel or a direct reverse TCP/QUIC path.
#[derive(Debug, clap::Args)]
pub struct ReceiveArgs {
    /// Remote source: user@host:/path/file or user@[ipv6]:/path/file.
    pub source: String,
    /// Local destination file.
    pub destination: PathBuf,
    /// Allow replacing an existing destination or resetting residual state.
    #[arg(long)]
    pub overwrite: bool,
    /// Number of data connections, 1..=32.
    #[arg(long, default_value_t = qsync_core::config::DEFAULT_PARALLEL)]
    pub parallel: usize,
    /// Chunk size, 4..=64 MiB and 1 MiB aligned; default 16 MiB for TCP.
    #[arg(long, value_parser = parse_chunk_size)]
    pub chunk_size: Option<u32>,
    /// Memory budget passed to the remote sender: auto or a size such as 512M/2G.
    #[arg(long, default_value = "auto")]
    pub memory_limit: String,
    /// Bytes received before forcing a checkpoint commit.
    #[arg(long, default_value = "16MiB", value_parser = parse_positive_size)]
    pub checkpoint_bytes: u64,
    /// Maximum time between checkpoint commits.
    #[arg(long, default_value = "100ms", value_parser = parse_duration)]
    pub checkpoint_interval: Duration,
    /// Uncommitted chunks allowed per worker, 1..=8; default 2 for TCP.
    #[arg(long, value_parser = parse_inflight)]
    pub inflight_chunks: Option<usize>,
    /// Timeout for remote sender data connects to the reverse tunnel.
    #[arg(long, default_value = "10s", value_parser = parse_duration)]
    pub connect_timeout: Duration,
    /// Receiver idle timeout before aborting.
    #[arg(long, default_value = "60s", value_parser = parse_duration)]
    pub idle_timeout: Duration,
    /// Aggregate sender bandwidth limit in bytes per second, e.g. 100m or
    /// 500k; forwarded to the remote sender.
    #[arg(long, value_parser = parse_positive_size)]
    pub bw_limit: Option<u64>,
    /// SSH executable.
    #[arg(long, default_value = "ssh")]
    pub ssh: String,
    /// Remote qsync executable on the source host.
    #[arg(long, default_value = "qsync")]
    pub remote_bin: String,
    /// Receiver write mode: buffered or direct (O_DIRECT when supported,
    /// with buffered fallback).
    #[arg(long, value_enum, default_value = "buffered")]
    pub write_mode: WriteMode,
    /// Data channel path: ssh (reverse SSH tunnel, default), direct
    /// (reverse TCP/QUIC connection from the source), or auto (direct first,
    /// fall back to the reverse SSH tunnel when no direct connection works).
    #[arg(long, value_enum, default_value = "ssh")]
    pub data_path: ReceiveDataPath,
    /// Data transport: auto, tcp or quic. QUIC is only available on direct
    /// paths.
    #[arg(long, default_value = "auto")]
    pub protocol: String,
    /// Independent QUIC connections, 1..=16; only used when QUIC is offered.
    #[arg(long, default_value = "1", value_parser = parse_quic_connections)]
    pub quic_connections: usize,
    /// Total QUIC UDP socket buffer budget, split across connections.
    #[arg(long, default_value = "64MiB", value_parser = parse_positive_size)]
    pub quic_udp_buffer: u64,
    /// Per-socket TCP send/receive buffer request for receive data sockets;
    /// unset keeps OS auto-tuning.
    #[arg(long, value_parser = parse_positive_size)]
    pub tcp_socket_buffer: Option<u64>,
    /// Receiver data port range A-B for direct/auto paths (also used for
    /// QUIC ports); keep unset for an ephemeral port.
    #[arg(long)]
    pub port_range: Option<String>,
    /// Receiver bind address for direct/auto data listeners; unset binds
    /// the wildcard dual-stack address. Not used with --data-path ssh.
    #[arg(long)]
    pub data_bind: Option<String>,
    /// Receiver address advertised to the remote sender for direct/auto;
    /// unset lets the remote sender use SSH_CONNECTION.
    #[arg(long)]
    pub data_host: Option<String>,
    /// Reverse SSH data carriers: auto (min(3, parallel)), 1, 2 or 3.
    /// Only used by --data-path ssh and the auto SSH fallback.
    #[arg(long, default_value = "auto", value_parser = parse_ssh_carriers)]
    pub ssh_carriers: SshCarriers,
    /// Verbose logs to stderr.
    #[arg(long)]
    pub verbose: bool,
}

/// Number of independent SSH data carriers for `qsync send` and `qsync receive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshCarriers {
    Auto,
    One,
    Two,
    Three,
}

impl SshCarriers {
    /// Returns the fixed carrier count, or None for automatic selection.
    pub fn fixed_count(self) -> Option<usize> {
        match self {
            Self::Auto => None,
            Self::One => Some(1),
            Self::Two => Some(2),
            Self::Three => Some(3),
        }
    }
}

/// Data path choices for `qsync receive`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ReceiveDataPath {
    /// Reverse SSH tunnel carried by the control SSH connection.
    Ssh,
    /// Direct reverse connection from the source to the receiver.
    Direct,
    /// Try direct first, then fall back to the reverse SSH tunnel.
    Auto,
}

impl ReceiveDataPath {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ssh => "ssh",
            Self::Direct => "direct",
            Self::Auto => "auto",
        }
    }
}

/// Internal parameters for `qsync sender --stdio`, started by
/// `qsync receive` over SSH. Not a public user command.
#[derive(Debug, clap::Args)]
pub struct SenderStdioArgs {
    /// Use stdin/stdout as the JSON Lines control channel.
    #[arg(long)]
    pub stdio: bool,
    /// Local source file on the source host.
    #[arg(long)]
    pub source: PathBuf,
    /// Loopback endpoint of an SSH reverse-forwarded data port, used for
    /// --data-path ssh and as the fallback for --data-path auto. Repeat for
    /// multiple reverse SSH carriers.
    #[arg(long, value_name = "HOST:PORT", action = ArgAction::Append)]
    pub connect: Vec<String>,
    /// Data channel path for this receive session.
    #[arg(long, value_enum, default_value = "ssh")]
    pub data_path: ReceiveDataPath,
    /// Data transport: auto, tcp or quic.
    #[arg(long, default_value = "auto")]
    pub protocol: String,
    /// Receiver address for direct connections; unset uses SSH_CONNECTION.
    #[arg(long)]
    pub data_host: Option<String>,
    /// Independent QUIC connections, 1..=16.
    #[arg(long, default_value = "1", value_parser = parse_quic_connections)]
    pub quic_connections: usize,
    /// Total QUIC UDP socket buffer budget, split across connections.
    #[arg(long, default_value = "64MiB", value_parser = parse_positive_size)]
    pub quic_udp_buffer: u64,
    /// Per-socket TCP send/receive buffer request for data sockets.
    #[arg(long, value_parser = parse_positive_size)]
    pub tcp_socket_buffer: Option<u64>,
    /// Number of data connections, 1..=32.
    #[arg(long, default_value_t = qsync_core::config::DEFAULT_PARALLEL)]
    pub parallel: usize,
    /// Chunk size, 4..=64 MiB and 1 MiB aligned; default 16 MiB for TCP.
    #[arg(long, value_parser = parse_chunk_size)]
    pub chunk_size: Option<u32>,
    /// Memory budget: auto or a size such as 512M/2G.
    #[arg(long, default_value = "auto")]
    pub memory_limit: String,
    /// Uncommitted chunks allowed per worker, 1..=8; default 2 for TCP.
    #[arg(long, value_parser = parse_inflight)]
    pub inflight_chunks: Option<usize>,
    /// Aggregate sender bandwidth limit in bytes per second, e.g. 100m or
    /// 500k.
    #[arg(long, value_parser = parse_positive_size)]
    pub bw_limit: Option<u64>,
    /// Timeout for data connects to the reverse-forwarded/direct receiver.
    #[arg(long, default_value = "10s", value_parser = parse_duration)]
    pub connect_timeout: Duration,
    /// QUIC connection idle timeout.
    #[arg(long, default_value = "60s", value_parser = parse_duration)]
    pub idle_timeout: Duration,
    /// Verbose logs to stderr.
    #[arg(long)]
    pub verbose: bool,
}

/// SOCKS5 password value whose Debug representation never reveals the secret.
#[derive(Clone)]
pub struct Socks5Password(String);

impl Socks5Password {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for Socks5Password {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("<redacted>")
    }
}

impl std::str::FromStr for Socks5Password {
    type Err = String;

    fn from_str(value: &str) -> std::result::Result<Self, Self::Err> {
        Ok(Self(value.to_string()))
    }
}

/// Data-plane transport served by `qsync server`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum ServerTransport {
    Tcp,
    Quic,
    Both,
}

impl ServerTransport {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Tcp => "tcp",
            Self::Quic => "quic",
            Self::Both => "both",
        }
    }
}

/// Path used for the TCP data connection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum DataPath {
    /// Try direct first; fall back to an SSH TCP tunnel when no direct
    /// connection was established.
    Auto,
    /// Only connect directly to the data port.
    Direct,
    /// Always forward the TCP data connection through SSH.
    Ssh,
    /// Always connect to the TCP data port through an external SOCKS5 proxy.
    Socks5,
}

/// Receiver write path selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum)]
pub enum WriteMode {
    /// Write through the filesystem page cache.
    #[default]
    Buffered,
    /// Try aligned O_DIRECT writes on supported filesystems and fall back to
    /// buffered I/O when direct I/O is unavailable or unaligned.
    Direct,
}

impl WriteMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Buffered => "buffered",
            Self::Direct => "direct",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServerMode {
    /// One-shot transfer over stdin/stdout, started by `qsync send`.
    Stdio,
    /// Foreground persistent server listening on a Unix control socket.
    Serve,
    /// Detached persistent server launcher (`--start`).
    Start,
    /// Stop a running persistent server (`--stop`).
    Stop,
    /// Internal stdio-to-Unix-socket relay (`--attach`).
    Attach,
}

#[derive(Debug, clap::Args)]
pub struct ServerArgs {
    /// Use stdin/stdout as the JSON Lines control channel.
    #[arg(long)]
    pub stdio: bool,
    /// Unix socket used by the persistent multi-transfer server.
    #[arg(long)]
    pub control_socket: Option<PathBuf>,
    /// Start a detached persistent server and wait until it is ready.
    #[arg(long)]
    pub start: bool,
    /// Stop a running persistent server.
    #[arg(long)]
    pub stop: bool,
    /// Internal stdio-to-socket relay used by `qsync send --server-socket`.
    #[arg(long, hide = true)]
    pub attach: bool,
    /// Data-plane transport to serve.
    #[arg(long, value_enum, default_value = "tcp")]
    pub transport: ServerTransport,
    /// Bytes received before forcing a checkpoint commit.
    #[arg(long, default_value = "16MiB", value_parser = parse_positive_size)]
    pub checkpoint_bytes: u64,
    /// Maximum time between checkpoint commits.
    #[arg(long, default_value = "100ms", value_parser = parse_duration)]
    pub checkpoint_interval: Duration,
    /// Exit after this long without a valid frame.
    #[arg(long, default_value = "60s", value_parser = parse_duration)]
    pub idle_timeout: Duration,
    /// Data port range, A-B. Defaults to an ephemeral port.
    #[arg(long)]
    pub port_range: Option<String>,
    /// Independent QUIC connections, 1..=16.
    #[arg(long, default_value = "1", value_parser = parse_quic_connections)]
    pub quic_connections: usize,
    /// Total QUIC UDP socket buffer budget, split across connections.
    #[arg(long, default_value = "64MiB", value_parser = parse_positive_size)]
    pub quic_udp_buffer: u64,
    /// Per-socket TCP send/receive buffer request for accepted data sockets;
    /// unset keeps OS auto-tuning.
    #[arg(long, value_parser = parse_positive_size)]
    pub tcp_socket_buffer: Option<u64>,
    /// Receiver write mode: buffered or direct (O_DIRECT when supported,
    /// with buffered fallback).
    #[arg(long, value_enum, default_value = "buffered")]
    pub write_mode: WriteMode,
    /// Verbose logs to stderr.
    #[arg(long)]
    pub verbose: bool,
}

impl ServerArgs {
    /// Resolve the server mode and reject conflicting CLI options.
    pub fn mode(&self) -> std::result::Result<ServerMode, qsync_core::QsyncError> {
        use qsync_core::QsyncError;

        if self.stdio {
            if self.control_socket.is_some() || self.start || self.stop || self.attach {
                return Err(QsyncError::Config(
                    "--stdio cannot be combined with --control-socket, --start, --stop or --attach"
                        .into(),
                ));
            }
            return Ok(ServerMode::Stdio);
        }

        let Some(socket) = &self.control_socket else {
            if self.start || self.stop || self.attach {
                return Err(QsyncError::Config(
                    "--start, --stop and --attach require --control-socket".into(),
                ));
            }
            return Err(QsyncError::Config(
                "qsync server must be started with --stdio or --control-socket".into(),
            ));
        };
        if socket.as_os_str().is_empty() {
            return Err(QsyncError::Config(
                "--control-socket must not be empty".into(),
            ));
        }
        if self.start && self.stop {
            return Err(QsyncError::Config(
                "--start and --stop cannot be combined".into(),
            ));
        }
        if self.attach && (self.start || self.stop) {
            return Err(QsyncError::Config(
                "--attach cannot be combined with --start or --stop".into(),
            ));
        }
        let mode = if self.attach {
            ServerMode::Attach
        } else if self.start {
            ServerMode::Start
        } else if self.stop {
            ServerMode::Stop
        } else {
            ServerMode::Serve
        };
        if matches!(mode, ServerMode::Serve | ServerMode::Start)
            && matches!(
                self.transport,
                ServerTransport::Quic | ServerTransport::Both
            )
        {
            if let Some(range) = &self.port_range {
                let available = port_range_len(range).map_err(QsyncError::Config)?;
                if available < self.quic_connections {
                    return Err(QsyncError::Config(format!(
                        "port range {range} has {available} ports but --quic-connections {} requires {}",
                        self.quic_connections, self.quic_connections
                    )));
                }
            }
        }
        Ok(mode)
    }
}

fn port_range_len(range: &str) -> std::result::Result<usize, String> {
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| "port range must be A-B".to_string())?;
    let start = start
        .parse::<u16>()
        .map_err(|_| format!("invalid port range {range:?}"))?;
    let end = end
        .parse::<u16>()
        .map_err(|_| format!("invalid port range {range:?}"))?;
    if start == 0 || start > end {
        return Err(format!("invalid port range {range:?}"));
    }
    Ok(end as usize - start as usize + 1)
}

fn parse_chunk_size(input: &str) -> std::result::Result<u32, String> {
    let bytes = parse_size(input)?;
    u32::try_from(bytes).map_err(|_| format!("chunk size {input:?} does not fit in u32"))
}

fn parse_positive_size(input: &str) -> std::result::Result<u64, String> {
    let bytes = parse_size(input)?;
    if bytes == 0 {
        return Err(format!("size {input:?} must be greater than zero"));
    }
    Ok(bytes)
}

/// Warn when a full 1 MiB data frame interval is not shorter than the known
/// idle timeout, since the receiver resets its idle timer only on full frames.
pub fn warn_bw_limit_idle(bw_limit: Option<u64>, idle_timeout: Duration) {
    let Some(rate) = bw_limit else {
        return;
    };
    if idle_timeout.is_zero() {
        return;
    }
    let frame_nanos = (1u128 << 20) * 1_000_000_000u128;
    let interval_nanos = frame_nanos.div_ceil(u128::from(rate));
    if interval_nanos >= idle_timeout.as_nanos() {
        eprintln!(
            "qsync: warning: --bw-limit {rate} B/s gives a 1 MiB frame interval of {:.1}s, which is not shorter than --idle-timeout {:?}; increase --idle-timeout to avoid idle timeouts",
            interval_nanos as f64 / 1_000_000_000.0,
            idle_timeout
        );
    }
}

fn parse_ssh_carriers(input: &str) -> std::result::Result<SshCarriers, String> {
    match input.trim() {
        "auto" => Ok(SshCarriers::Auto),
        "1" => Ok(SshCarriers::One),
        "2" => Ok(SshCarriers::Two),
        "3" => Ok(SshCarriers::Three),
        other => Err(format!(
            "invalid SSH carrier count {other:?}; expected auto, 1, 2 or 3"
        )),
    }
}

fn parse_quic_connections(input: &str) -> std::result::Result<usize, String> {
    let value = input
        .trim()
        .parse::<usize>()
        .map_err(|err| format!("invalid QUIC connection count {input:?}: {err}"))?;
    if !(1..=qsync_core::config::MAX_QUIC_CONNECTIONS).contains(&value) {
        return Err(format!(
            "QUIC connections must be 1..={}",
            qsync_core::config::MAX_QUIC_CONNECTIONS
        ));
    }
    Ok(value)
}

fn parse_inflight(input: &str) -> std::result::Result<usize, String> {
    let value = input
        .trim()
        .parse::<usize>()
        .map_err(|err| format!("invalid in-flight chunk count {input:?}: {err}"))?;
    if !(MIN_INFLIGHT_CHUNKS..=MAX_INFLIGHT_CHUNKS).contains(&value) {
        return Err(format!(
            "in-flight chunks must be {MIN_INFLIGHT_CHUNKS}..={MAX_INFLIGHT_CHUNKS}"
        ));
    }
    Ok(value)
}

/// Parse a duration with a single unit: `500ms`, `2s`, `1m` or `1h`.
pub fn parse_duration(input: &str) -> std::result::Result<Duration, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty duration".into());
    }

    let lower = trimmed.to_ascii_lowercase();
    let (number, multiplier_ms) = if let Some(value) = lower.strip_suffix("ms") {
        (value, 1u64)
    } else if let Some(value) = lower.strip_suffix('s') {
        (value, 1000u64)
    } else if let Some(value) = lower.strip_suffix('m') {
        (value, 60_000u64)
    } else if let Some(value) = lower.strip_suffix('h') {
        (value, 3_600_000u64)
    } else {
        return Err(format!(
            "invalid duration {input:?}: expected 500ms, 2s, 1m or 1h"
        ));
    };

    let number = number
        .trim()
        .parse::<u64>()
        .map_err(|err| format!("invalid duration {input:?}: {err}"))?;
    let millis = number
        .checked_mul(multiplier_ms)
        .ok_or_else(|| format!("duration {input:?} overflows u64"))?;
    if millis == 0 {
        return Err(format!("duration {input:?} must be greater than zero"));
    }
    Ok(Duration::from_millis(millis))
}

/// Parse a size with optional binary/decimal suffix. v0.1 uses this for CLI
/// validation; the transfer engine itself works in bytes.
pub fn parse_size(input: &str) -> std::result::Result<u64, String> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err("empty size".into());
    }

    let upper = trimmed.to_ascii_uppercase();
    let (number, multiplier) = if let Some(value) = upper.strip_suffix("TIB") {
        (value, 1024u64.pow(4))
    } else if let Some(value) = upper.strip_suffix("GIB") {
        (value, 1024u64.pow(3))
    } else if let Some(value) = upper.strip_suffix("MIB") {
        (value, 1024u64.pow(2))
    } else if let Some(value) = upper.strip_suffix("KIB") {
        (value, 1024u64)
    } else if let Some(value) = upper.strip_suffix("TB") {
        (value, 1000u64.pow(4))
    } else if let Some(value) = upper.strip_suffix("GB") {
        (value, 1000u64.pow(3))
    } else if let Some(value) = upper.strip_suffix("MB") {
        (value, 1000u64.pow(2))
    } else if let Some(value) = upper.strip_suffix("KB") {
        (value, 1000u64)
    } else if let Some(value) = upper.strip_suffix('T') {
        (value, 1024u64.pow(4))
    } else if let Some(value) = upper.strip_suffix('G') {
        (value, 1024u64.pow(3))
    } else if let Some(value) = upper.strip_suffix('M') {
        (value, 1024u64.pow(2))
    } else if let Some(value) = upper.strip_suffix('K') {
        (value, 1024u64)
    } else if let Some(value) = upper.strip_suffix('B') {
        (value, 1)
    } else {
        (upper.as_str(), 1)
    };

    let number = number
        .trim()
        .parse::<u64>()
        .map_err(|err| format!("invalid size {input:?}: {err}"))?;
    number
        .checked_mul(multiplier)
        .ok_or_else(|| format!("size {input:?} overflows u64"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_binary_sizes() {
        assert_eq!(parse_size("16MiB").unwrap(), 16 * 1024 * 1024);
        assert_eq!(parse_size("2G").unwrap(), 2 * 1024 * 1024 * 1024);
        assert_eq!(parse_size("512M").unwrap(), 512 * 1024 * 1024);
        assert_eq!(parse_size("123").unwrap(), 123);
    }

    #[test]
    fn rejects_bad_sizes() {
        assert!(parse_size("").is_err());
        assert!(parse_size("nope").is_err());
        assert!(parse_size("16MiBx").is_err());
    }

    #[test]
    fn chunk_size_parser_rejects_overflow() {
        assert!(parse_chunk_size("5GiB").is_err());
    }

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("500ms").unwrap(), Duration::from_millis(500));
        assert_eq!(parse_duration("2s").unwrap(), Duration::from_secs(2));
        assert_eq!(parse_duration("1m").unwrap(), Duration::from_secs(60));
        assert_eq!(parse_duration("1h").unwrap(), Duration::from_secs(3600));
        assert_eq!(
            parse_duration(" 250MS ").unwrap(),
            Duration::from_millis(250)
        );
    }

    #[test]
    fn rejects_bad_durations() {
        assert!(parse_duration("").is_err());
        assert!(parse_duration("0s").is_err());
        assert!(parse_duration("2").is_err());
        assert!(parse_duration("2d").is_err());
        assert!(parse_duration("-1s").is_err());
    }

    #[test]
    fn parses_positive_sizes() {
        assert_eq!(parse_positive_size("256MiB").unwrap(), 256 * 1024 * 1024);
        assert_eq!(parse_positive_size("100m").unwrap(), 100 * 1024 * 1024);
        assert_eq!(parse_positive_size("500k").unwrap(), 500 * 1024);
        assert!(parse_positive_size("0").is_err());
        assert!(parse_positive_size("0MiB").is_err());
    }

    #[test]
    fn parses_bw_limit_for_send_receive_and_sender() {
        let cli = Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--bw-limit",
            "100m",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.bw_limit, Some(100 * 1024 * 1024));

        let cli = Cli::try_parse_from([
            "qsync",
            "receive",
            "host:/source.bin",
            "dest.bin",
            "--bw-limit",
            "500k",
        ])
        .unwrap();
        let Command::Receive(args) = cli.command else {
            panic!("expected receive command");
        };
        assert_eq!(args.bw_limit, Some(500 * 1024));

        let cli = Cli::try_parse_from([
            "qsync",
            "sender",
            "--stdio",
            "--source",
            "source.bin",
            "--connect",
            "127.0.0.1:41000",
            "--bw-limit",
            "2m",
        ])
        .unwrap();
        let Command::Sender(args) = cli.command else {
            panic!("expected sender command");
        };
        assert_eq!(args.bw_limit, Some(2 * 1024 * 1024));

        for value in ["0", "0m", "nope", "-1m"] {
            assert!(
                Cli::try_parse_from([
                    "qsync",
                    "send",
                    "source.bin",
                    "host:/dest.bin",
                    "--bw-limit",
                    value,
                ])
                .is_err(),
                "expected --bw-limit {value} to be rejected"
            );
        }
        assert!(Cli::try_parse_from(["qsync", "server", "--stdio", "--bw-limit", "1m"]).is_err());
    }

    #[test]
    fn parses_inflight_range() {
        assert_eq!(parse_inflight("1").unwrap(), 1);
        assert_eq!(parse_inflight("8").unwrap(), 8);
        assert!(parse_inflight("0").is_err());
        assert!(parse_inflight("9").is_err());
        assert!(parse_inflight("nope").is_err());
    }

    #[test]
    fn parses_quic_connection_range() {
        assert_eq!(parse_quic_connections("1").unwrap(), 1);
        assert_eq!(parse_quic_connections("16").unwrap(), 16);
        assert!(parse_quic_connections("0").is_err());
        assert!(parse_quic_connections("17").is_err());
        assert!(parse_quic_connections("nope").is_err());
    }

    #[test]
    fn quic_defaults_are_stable() {
        let cli = Cli::try_parse_from(["qsync", "send", "source.bin", "host:/dest.bin"]).unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.quic_connections, 1);
        assert_eq!(args.quic_udp_buffer, 64 * 1024 * 1024);
        assert_eq!(args.tcp_socket_buffer, None);
        assert_eq!(args.write_mode, WriteMode::Buffered);

        let cli = Cli::try_parse_from(["qsync", "server", "--stdio"]).unwrap();
        let Command::Server(args) = cli.command else {
            panic!("expected server command");
        };
        assert_eq!(args.quic_connections, 1);
        assert_eq!(args.quic_udp_buffer, 64 * 1024 * 1024);
        assert_eq!(args.tcp_socket_buffer, None);
        assert_eq!(args.write_mode, WriteMode::Buffered);
    }

    #[test]
    fn parses_write_mode() {
        let cli = Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--write-mode",
            "direct",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.write_mode, WriteMode::Direct);

        let cli =
            Cli::try_parse_from(["qsync", "server", "--stdio", "--write-mode", "direct"]).unwrap();
        let Command::Server(args) = cli.command else {
            panic!("expected server command");
        };
        assert_eq!(args.write_mode, WriteMode::Direct);

        assert!(
            Cli::try_parse_from([
                "qsync",
                "send",
                "source.bin",
                "host:/dest.bin",
                "--write-mode",
                "c2",
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_tcp_socket_buffer() {
        let cli = Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--tcp-socket-buffer",
            "32MiB",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.tcp_socket_buffer, Some(32 * 1024 * 1024));

        let cli =
            Cli::try_parse_from(["qsync", "server", "--stdio", "--tcp-socket-buffer", "16MiB"])
                .unwrap();
        let Command::Server(args) = cli.command else {
            panic!("expected server command");
        };
        assert_eq!(args.tcp_socket_buffer, Some(16 * 1024 * 1024));

        assert!(
            Cli::try_parse_from([
                "qsync",
                "send",
                "source.bin",
                "host:/dest.bin",
                "--tcp-socket-buffer",
                "0",
            ])
            .is_err()
        );
    }

    #[test]
    fn server_defaults_match_core_constants() {
        let cli = Cli::try_parse_from(["qsync", "server", "--stdio"]).unwrap();
        let Command::Server(args) = cli.command else {
            panic!("expected server command");
        };
        assert_eq!(
            args.checkpoint_bytes,
            qsync_core::config::DEFAULT_CHECKPOINT_BYTES
        );
        assert_eq!(
            args.checkpoint_interval,
            Duration::from_millis(qsync_core::config::DEFAULT_CHECKPOINT_INTERVAL_MS)
        );
        assert_eq!(args.idle_timeout, Duration::from_secs(60));
    }

    #[test]
    fn send_defaults_match_server_defaults() {
        let send = Cli::try_parse_from(["qsync", "send", "source.bin", "host:/dest.bin"]).unwrap();
        let Command::Send(send) = send.command else {
            panic!("expected send command");
        };
        let server = Cli::try_parse_from(["qsync", "server", "--stdio"]).unwrap();
        let Command::Server(server) = server.command else {
            panic!("expected server command");
        };
        assert_eq!(send.checkpoint_bytes, server.checkpoint_bytes);
        assert_eq!(send.checkpoint_interval, server.checkpoint_interval);
        assert_eq!(send.idle_timeout, server.idle_timeout);
        assert_eq!(send.protocol, "auto");
        assert_eq!(send.data_path, DataPath::Auto);
        assert_eq!(send.ssh_carriers, SshCarriers::Auto);
        assert_eq!(send.chunk_size, None);
        assert_eq!(send.inflight_chunks, None);
        assert_eq!(send.tcp_socket_buffer, None);
        assert_eq!(server.tcp_socket_buffer, None);
        assert_eq!(send.write_mode, WriteMode::Buffered);
        assert_eq!(server.write_mode, WriteMode::Buffered);
        assert_eq!(send.connect_timeout, Duration::from_secs(10));
    }

    #[test]
    fn send_accepts_configurable_knobs() {
        let cli = Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--checkpoint-bytes",
            "128MiB",
            "--checkpoint-interval",
            "500ms",
            "--chunk-size",
            "8MiB",
            "--inflight-chunks",
            "4",
            "--connect-timeout",
            "3s",
            "--idle-timeout",
            "1m",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.checkpoint_bytes, 128 * 1024 * 1024);
        assert_eq!(args.checkpoint_interval, Duration::from_millis(500));
        assert_eq!(args.chunk_size, Some(8 * 1024 * 1024));
        assert_eq!(args.inflight_chunks, Some(4));
        assert_eq!(args.connect_timeout, Duration::from_secs(3));
        assert_eq!(args.idle_timeout, Duration::from_secs(60));
    }

    #[test]
    fn send_parses_ssh_carriers() {
        for (value, expected) in [
            ("auto", SshCarriers::Auto),
            ("1", SshCarriers::One),
            ("2", SshCarriers::Two),
            ("3", SshCarriers::Three),
        ] {
            let cli = Cli::try_parse_from([
                "qsync",
                "send",
                "source.bin",
                "host:/dest.bin",
                "--ssh-carriers",
                value,
            ])
            .unwrap();
            let Command::Send(args) = cli.command else {
                panic!("expected send command");
            };
            assert_eq!(args.ssh_carriers, expected);
        }
        for value in ["0", "4", "2.0", "nope"] {
            assert!(
                Cli::try_parse_from([
                    "qsync",
                    "send",
                    "source.bin",
                    "host:/dest.bin",
                    "--ssh-carriers",
                    value,
                ])
                .is_err()
            );
        }
    }

    #[test]
    fn parses_data_path_values() {
        let cli = Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--data-path",
            "ssh",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.data_path, DataPath::Ssh);

        let cli = Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--data-path",
            "direct",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.data_path, DataPath::Direct);

        let cli = Cli::try_parse_from([
            "qsync",
            "send",
            "source.bin",
            "host:/dest.bin",
            "--data-path",
            "socks5",
            "--socks5",
            "127.0.0.1:1080",
            "--socks5-user",
            "alice",
            "--socks5-password",
            "secret",
        ])
        .unwrap();
        let Command::Send(args) = cli.command else {
            panic!("expected send command");
        };
        assert_eq!(args.data_path, DataPath::Socks5);
        assert_eq!(args.socks5.as_deref(), Some("127.0.0.1:1080"));
        assert_eq!(args.socks5_user.as_deref(), Some("alice"));
        assert_eq!(
            args.socks5_password.as_ref().map(Socks5Password::as_str),
            Some("secret")
        );
        let debug = format!("{args:?}");
        assert!(debug.contains("<redacted>"), "{debug}");
        assert!(!debug.contains("secret"), "{debug}");

        assert!(
            Cli::try_parse_from([
                "qsync",
                "send",
                "source.bin",
                "host:/dest.bin",
                "--data-path",
                "udp",
            ])
            .is_err()
        );
    }

    #[test]
    fn send_rejects_inflight_above_limit() {
        assert!(
            Cli::try_parse_from([
                "qsync",
                "send",
                "source.bin",
                "host:/dest.bin",
                "--inflight-chunks",
                "9",
            ])
            .is_err()
        );
    }

    #[test]
    fn server_modes_validate_persistent_options() {
        let parse_server = |args: &[&str]| {
            let mut argv = vec!["qsync", "server"];
            argv.extend_from_slice(args);
            let cli = Cli::try_parse_from(argv).unwrap();
            match cli.command {
                Command::Server(args) => args,
                _ => panic!("expected server command"),
            }
        };

        assert_eq!(
            parse_server(&["--stdio"]).mode().unwrap(),
            ServerMode::Stdio
        );
        assert_eq!(
            parse_server(&["--control-socket", "/tmp/qsync.sock"])
                .mode()
                .unwrap(),
            ServerMode::Serve
        );
        assert_eq!(
            parse_server(&["--control-socket", "/tmp/qsync.sock", "--start"])
                .mode()
                .unwrap(),
            ServerMode::Start
        );
        assert_eq!(
            parse_server(&["--control-socket", "/tmp/qsync.sock", "--stop"])
                .mode()
                .unwrap(),
            ServerMode::Stop
        );
        assert_eq!(
            parse_server(&["--control-socket", "/tmp/qsync.sock", "--attach"])
                .mode()
                .unwrap(),
            ServerMode::Attach
        );

        assert!(parse_server(&[]).mode().is_err());
        assert!(
            parse_server(&["--stdio", "--control-socket", "/tmp/qsync.sock"])
                .mode()
                .is_err()
        );
        assert!(
            parse_server(&["--control-socket", "/tmp/qsync.sock", "--start", "--stop"])
                .mode()
                .is_err()
        );
        assert!(
            parse_server(&["--control-socket", "/tmp/qsync.sock", "--attach", "--start"])
                .mode()
                .is_err()
        );
        assert!(parse_server(&["--start"]).mode().is_err());
        assert!(
            Cli::try_parse_from(["qsync", "server", "--control-socket", "", "--stop"]).is_err()
        );
        assert_eq!(
            parse_server(&["--control-socket", "/tmp/qsync.sock", "--transport", "quic"])
                .mode()
                .unwrap(),
            ServerMode::Serve
        );
        assert_eq!(
            parse_server(&["--control-socket", "/tmp/qsync.sock", "--transport", "both"])
                .mode()
                .unwrap(),
            ServerMode::Serve
        );
        assert!(
            parse_server(&[
                "--control-socket",
                "/tmp/qsync.sock",
                "--transport",
                "quic",
                "--port-range",
                "41000-41000",
                "--quic-connections",
                "2",
            ])
            .mode()
            .is_err()
        );
    }

    #[test]
    fn receive_defaults_and_parses_data_path_options() {
        let cli = Cli::try_parse_from([
            "qsync",
            "receive",
            "user@host:/tmp/src.bin",
            "/tmp/dest.bin",
        ])
        .unwrap();
        let Command::Receive(args) = cli.command else {
            panic!("expected receive command");
        };
        assert_eq!(args.parallel, qsync_core::config::DEFAULT_PARALLEL);
        assert_eq!(args.chunk_size, None);
        assert_eq!(args.inflight_chunks, None);
        assert_eq!(args.checkpoint_bytes, 16 * 1024 * 1024);
        assert_eq!(args.checkpoint_interval, Duration::from_millis(100));
        assert_eq!(args.idle_timeout, Duration::from_secs(60));
        assert_eq!(args.connect_timeout, Duration::from_secs(10));
        assert_eq!(args.write_mode, WriteMode::Buffered);
        assert_eq!(args.data_path, ReceiveDataPath::Ssh);
        assert_eq!(args.protocol, "auto");
        assert_eq!(args.quic_connections, 1);
        assert_eq!(args.quic_udp_buffer, 64 * 1024 * 1024);
        assert_eq!(args.tcp_socket_buffer, None);
        assert_eq!(args.port_range, None);
        assert_eq!(args.data_bind, None);
        assert_eq!(args.data_host, None);
        assert_eq!(args.ssh_carriers, SshCarriers::Auto);
        assert!(!args.overwrite);
        assert_eq!(args.ssh, "ssh");
        assert_eq!(args.remote_bin, "qsync");

        let cli = Cli::try_parse_from([
            "qsync",
            "receive",
            "user@host:/tmp/src.bin",
            "/tmp/dest.bin",
            "--data-path",
            "direct",
            "--protocol",
            "quic",
            "--quic-connections",
            "2",
            "--quic-udp-buffer",
            "32MiB",
            "--tcp-socket-buffer",
            "16MiB",
            "--port-range",
            "41000-41010",
            "--data-bind",
            "127.0.0.1",
            "--data-host",
            "127.0.0.1",
        ])
        .unwrap();
        let Command::Receive(args) = cli.command else {
            panic!("expected receive command");
        };
        assert_eq!(args.data_path, ReceiveDataPath::Direct);
        assert_eq!(args.protocol, "quic");
        assert_eq!(args.quic_connections, 2);
        assert_eq!(args.quic_udp_buffer, 32 * 1024 * 1024);
        assert_eq!(args.tcp_socket_buffer, Some(16 * 1024 * 1024));
        assert_eq!(args.port_range.as_deref(), Some("41000-41010"));
        assert_eq!(args.data_bind.as_deref(), Some("127.0.0.1"));
        assert_eq!(args.data_host.as_deref(), Some("127.0.0.1"));

        assert!(
            Cli::try_parse_from([
                "qsync",
                "receive",
                "user@host:/tmp/src.bin",
                "/tmp/dest.bin",
                "--blake3",
            ])
            .is_err()
        );
    }

    #[test]
    fn parses_hidden_sender_stdio_command() {
        let cli = Cli::try_parse_from([
            "qsync",
            "sender",
            "--stdio",
            "--source",
            "/tmp/src.bin",
            "--connect",
            "127.0.0.1:41000",
            "--connect",
            "127.0.0.1:41001",
            "--parallel",
            "4",
            "--chunk-size",
            "8MiB",
        ])
        .unwrap();
        let Command::Sender(args) = cli.command else {
            panic!("expected hidden sender command");
        };
        assert!(args.stdio);
        assert_eq!(args.source, PathBuf::from("/tmp/src.bin"));
        assert_eq!(args.connect, vec!["127.0.0.1:41000", "127.0.0.1:41001"]);
        assert_eq!(args.parallel, 4);
        assert_eq!(args.chunk_size, Some(8 * 1024 * 1024));
    }
}
