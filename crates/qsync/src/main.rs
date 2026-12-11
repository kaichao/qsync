mod cli;

use anyhow::Result;
use clap::Parser;

fn main() -> Result<()> {
    let filter = tracing_subscriber::EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();

    let cli = cli::Cli::parse();
    match cli.command {
        cli::Command::Send { .. } => {
            anyhow::bail!("qsync send is not implemented yet (M4)")
        }
        cli::Command::Server { .. } => {
            anyhow::bail!("qsync server is not implemented yet (M4)")
        }
    }
}
