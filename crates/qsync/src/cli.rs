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
    Send {
        /// Local source file.
        source: String,
        /// Remote destination: user@host:/path/file
        destination: String,
        /// Number of TCP data connections.
        #[arg(long, default_value_t = qsync_core::config::DEFAULT_PARALLEL)]
        parallel: usize,
        /// Chunk size, e.g. 16MiB.
        #[arg(long, default_value = "16MiB")]
        chunk_size: String,
        /// Allow replacing an existing destination.
        #[arg(long)]
        overwrite: bool,
    },
    /// Internal receiver side, started by `qsync send` over SSH.
    Server {
        /// Use stdin/stdout as the JSON Lines control channel.
        #[arg(long)]
        stdio: bool,
    },
}
