use std::path::PathBuf;

use clap::{Parser, Subcommand};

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

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Send one local file to a remote file.
    Send(SendArgs),
    /// Internal receiver side, started by `qsync send` over SSH.
    Server(ServerArgs),
}

#[derive(Debug, clap::Args)]
pub struct SendArgs {
    /// Local source file.
    pub source: PathBuf,
    /// Remote destination: user@host:/path/file or user@[ipv6]:/path/file.
    pub destination: String,
    /// Number of TCP data connections, 1..=32.
    #[arg(long, default_value_t = qsync_core::config::DEFAULT_PARALLEL)]
    pub parallel: usize,
    /// Chunk size, 4..=64 MiB and 1 MiB aligned.
    #[arg(long, default_value = "16MiB", value_parser = parse_chunk_size)]
    pub chunk_size: u32,
    /// Memory budget: auto or a size such as 512M/2G.
    #[arg(long, default_value = "auto")]
    pub memory_limit: String,
    /// Server data port range, A-B.
    #[arg(long)]
    pub port_range: Option<String>,
    /// SSH executable.
    #[arg(long, default_value = "ssh")]
    pub ssh: String,
    /// Remote qsync executable.
    #[arg(long, default_value = "qsync")]
    pub remote_bin: String,
    /// Allow replacing an existing destination or resetting residual state.
    #[arg(long)]
    pub overwrite: bool,
    /// v0.1 only accepts off.
    #[arg(long, default_value = "off")]
    pub encrypt: String,
    /// v0.1 only accepts tcp.
    #[arg(long, default_value = "tcp")]
    pub protocol: String,
    /// Verbose logs to stderr.
    #[arg(long)]
    pub verbose: bool,
}

#[derive(Debug, clap::Args)]
pub struct ServerArgs {
    /// Use stdin/stdout as the JSON Lines control channel.
    #[arg(long)]
    pub stdio: bool,
    /// Data port range, A-B. Defaults to an ephemeral port.
    #[arg(long)]
    pub port_range: Option<String>,
    /// Verbose logs to stderr.
    #[arg(long)]
    pub verbose: bool,
}

fn parse_chunk_size(input: &str) -> std::result::Result<u32, String> {
    let bytes = parse_size(input)?;
    u32::try_from(bytes).map_err(|_| format!("chunk size {input:?} does not fit in u32"))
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
}
