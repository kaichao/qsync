mod cli;
mod client;
mod flow_balance;
mod net;
mod persistent;
mod quic;
mod receive;
mod server;
mod session;
mod socks;
mod ssh;
mod ssh_carriers;
mod tcp;

use clap::Parser;
use tracing_subscriber::EnvFilter;

fn main() {
    let cli = cli::Cli::parse();
    let verbose = match &cli.command {
        cli::Command::Send(args) => args.verbose,
        cli::Command::Receive(args) => args.verbose,
        cli::Command::Sender(args) => args.verbose,
        cli::Command::Server(args) => args.verbose,
    };
    init_tracing(verbose);

    let result = match cli.command {
        cli::Command::Send(args) => client::run(args),
        cli::Command::Receive(args) => receive::run(args),
        cli::Command::Sender(args) => client::run_sender_stdio(args),
        cli::Command::Server(args) => server::run(args),
    };

    if let Err(err) = result {
        eprintln!("qsync: {err}");
        std::process::exit(err.exit_code() as i32);
    }
}

fn init_tracing(verbose: bool) {
    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new(if verbose { "debug" } else { "info" }));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}
