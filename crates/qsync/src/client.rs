use std::fs;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::Duration;

use qsync_core::checkpoint::SourceIdentity;
use qsync_core::config::{
    CHUNK_SIZE_ALIGNMENT, MAX_CHUNK_SIZE, MAX_PARALLEL, MIN_CHUNK_SIZE, MIN_PARALLEL,
};
use qsync_core::protocol::control::{
    ControlMessage, PROTOCOL_VERSION, TOKEN_BYTES, TRANSFER_ID_BYTES,
};
use qsync_core::resource::MemoryBudget;
use qsync_core::transfer::sender::{Progress, SenderOptions, send};
use qsync_core::{QsyncError, Result};

use crate::cli::{SendArgs, parse_size};
use crate::session::ControlChannel;
use crate::ssh::{RemoteServerOptions, parse_destination, remote_command};

const READY_TIMEOUT: Duration = Duration::from_secs(10);
const CONFIG_TIMEOUT: Duration = Duration::from_secs(60);
const RESULT_TIMEOUT: Duration = Duration::from_secs(3600);

pub fn run(args: SendArgs) -> Result<()> {
    validate_args(&args)?;
    let remote = parse_destination(&args.destination)?;

    let metadata = fs::metadata(&args.source).map_err(|err| {
        QsyncError::Target(format!("stat source {}: {err}", args.source.display()))
    })?;
    if !metadata.is_file() {
        return Err(QsyncError::Target(format!(
            "source {} is not a regular file",
            args.source.display()
        )));
    }
    let file_size = metadata.len();
    let source = SourceIdentity::from_metadata(&metadata)?;

    let command = remote_command(RemoteServerOptions {
        remote_bin: &args.remote_bin,
        port_range: args.port_range.as_deref(),
        verbose: args.verbose,
        checkpoint_bytes: args.checkpoint_bytes,
        checkpoint_interval: args.checkpoint_interval,
        idle_timeout: args.idle_timeout,
    });
    let mut channel = ControlChannel::spawn(&args.ssh, &remote.ssh_target, &command)?;

    let ready = channel.recv(READY_TIMEOUT).map_err(|err| match err {
        QsyncError::DataConnection(message) => QsyncError::Ssh(message),
        other => other,
    })?;
    let (port, token, protocol) = match ready {
        ControlMessage::Ready {
            port,
            token,
            protocol,
        } => (port, token, protocol),
        other => return Err(unexpected("ready", &other)),
    };
    if protocol != PROTOCOL_VERSION {
        return Err(QsyncError::Incompatible(format!(
            "server control protocol {protocol}"
        )));
    }
    let token = decode_fixed::<TOKEN_BYTES>(&token, "ready.token")?;

    channel.send(&ControlMessage::FileInfo {
        protocol: PROTOCOL_VERSION,
        dest_path: remote.path.clone(),
        overwrite: args.overwrite,
        file_size,
        chunk_size: args.chunk_size,
        parallel: args.parallel as u8,
        source,
    })?;

    let config_message = channel.recv(CONFIG_TIMEOUT)?;
    if let ControlMessage::Error { code, message } = &config_message {
        return Err(QsyncError::from_code(*code, message.clone()));
    }
    let ControlMessage::Config {
        transfer_id,
        chunk_size,
        ..
    } = &config_message
    else {
        return Err(unexpected("config", &config_message));
    };
    let transfer_id = decode_fixed::<TRANSFER_ID_BYTES>(transfer_id, "config.transfer_id")?;
    let bitmap = config_message
        .resume_bitmap(file_size)?
        .ok_or_else(|| QsyncError::Protocol("config message has no resume bitmap".into()))?;
    let chunk_size = *chunk_size;

    if bitmap.is_complete() {
        channel.send(&ControlMessage::Finish)?;
        finish_result(&mut channel)?;
        return Ok(());
    }

    let streams = connect_streams(
        &remote.connect_host,
        port,
        args.parallel,
        args.connect_timeout,
    )?;
    let progress = Arc::new(Progress::default());
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let progress_thread = {
        let progress = Arc::clone(&progress);
        thread::spawn(move || {
            let mut last = 0u64;
            loop {
                match stop_rx.recv_timeout(Duration::from_secs(1)) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {
                        let bytes = progress.bytes();
                        if bytes != last {
                            eprintln!("qsync: sent {:.1} MiB", bytes as f64 / (1024.0 * 1024.0));
                            last = bytes;
                        }
                    }
                }
            }
        })
    };

    let send_result = send(
        SenderOptions {
            source: args.source.clone(),
            expected_source: source,
            chunk_size,
            parallel: args.parallel,
            inflight: args.inflight_chunks,
            resume_bitmap: bitmap,
            transfer_id,
            token,
            progress: Some(Arc::clone(&progress)),
        },
        streams,
    );
    let _ = stop_tx.send(());
    let _ = progress_thread.join();
    let stats = send_result?;

    channel.send(&ControlMessage::Finish)?;
    finish_result(&mut channel)?;
    eprintln!(
        "qsync: sent {} bytes in {:.3}s ({:.1} MiB/s), {} chunks, {} resumed",
        stats.bytes_sent,
        stats.elapsed.as_secs_f64(),
        throughput_mib_s(stats.bytes_sent, stats.elapsed),
        stats.total_chunks,
        stats.resumed_chunks,
    );
    Ok(())
}

fn finish_result(channel: &mut ControlChannel) -> Result<()> {
    let result = channel.recv(RESULT_TIMEOUT)?;
    match result {
        ControlMessage::Result { status, .. } => {
            if !matches!(status, qsync_core::protocol::control::ResultStatus::Ok) {
                return Err(QsyncError::Protocol("result status is not ok".into()));
            }
        }
        ControlMessage::Error { code, message } => {
            return Err(QsyncError::from_code(code, message));
        }
        other => return Err(unexpected("result", &other)),
    }
    channel.finish()
}

fn validate_args(args: &SendArgs) -> Result<()> {
    if args.encrypt != "off" {
        return Err(QsyncError::Config(
            "v0.1 only supports --encrypt off".into(),
        ));
    }
    if args.protocol != "tcp" {
        return Err(QsyncError::Config(
            "v0.1 only supports --protocol tcp".into(),
        ));
    }
    if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&args.parallel) {
        return Err(QsyncError::Config(format!(
            "parallel must be {MIN_PARALLEL}..={MAX_PARALLEL}"
        )));
    }
    if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&args.chunk_size)
        || args.chunk_size % CHUNK_SIZE_ALIGNMENT != 0
    {
        return Err(QsyncError::Config(format!(
            "chunk size must be {MIN_CHUNK_SIZE}..={MAX_CHUNK_SIZE} and {CHUNK_SIZE_ALIGNMENT}-byte aligned"
        )));
    }
    let memory_limit = parse_memory_limit(&args.memory_limit)?;
    let budget = MemoryBudget::detect(memory_limit, args.parallel)?;
    tracing::debug!(
        available = budget.available,
        budget = budget.budget,
        required = budget.required,
        "memory budget"
    );
    Ok(())
}

fn parse_memory_limit(value: &str) -> Result<Option<u64>> {
    if value == "auto" {
        return Ok(None);
    }
    parse_size(value).map(Some).map_err(QsyncError::Config)
}

fn connect_streams(
    host: &str,
    port: u16,
    count: usize,
    timeout: Duration,
) -> Result<Vec<TcpStream>> {
    let addresses: Vec<_> = (host, port)
        .to_socket_addrs()
        .map_err(|err| QsyncError::DataConnection(format!("resolve {host}:{port}: {err}")))?
        .collect();
    if addresses.is_empty() {
        return Err(QsyncError::DataConnection(format!(
            "no addresses for {host}:{port}"
        )));
    }

    let mut streams = Vec::with_capacity(count);
    for _ in 0..count {
        let mut last_error = None;
        let mut connected = None;
        for address in &addresses {
            match TcpStream::connect_timeout(address, timeout) {
                Ok(stream) => {
                    connected = Some(stream);
                    break;
                }
                Err(err) => last_error = Some(err),
            }
        }
        let stream = connected.ok_or_else(|| {
            QsyncError::DataConnection(format!(
                "connect {host}:{port}: {}",
                last_error
                    .map(|err| err.to_string())
                    .unwrap_or_else(|| "no address".into())
            ))
        })?;
        stream.set_nodelay(true).ok();
        streams.push(stream);
    }
    Ok(streams)
}

fn decode_fixed<const N: usize>(value: &str, field: &str) -> Result<[u8; N]> {
    let bytes = hex::decode(value)
        .map_err(|err| QsyncError::Protocol(format!("{field} is not valid hex: {err}")))?;
    bytes
        .try_into()
        .map_err(|_| QsyncError::Protocol(format!("{field} has invalid length")))
}

fn unexpected(expected: &str, message: &ControlMessage) -> QsyncError {
    let name = match message {
        ControlMessage::Ready { .. } => "ready",
        ControlMessage::FileInfo { .. } => "file_info",
        ControlMessage::Config { .. } => "config",
        ControlMessage::Error { .. } => "error",
        ControlMessage::Finish => "finish",
        ControlMessage::Result { .. } => "result",
    };
    QsyncError::Protocol(format!("expected {expected}, got {name}"))
}

fn throughput_mib_s(bytes: u64, elapsed: Duration) -> f64 {
    if elapsed.is_zero() {
        return 0.0;
    }
    bytes as f64 / (1024.0 * 1024.0) / elapsed.as_secs_f64()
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
}
