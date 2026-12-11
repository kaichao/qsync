use std::io::{BufReader, BufWriter, Write};
use std::net::TcpListener;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver as MpscReceiver};
use std::thread;
use std::time::Duration;

use qsync_core::config::{DEFAULT_CHECKPOINT_BYTES, DEFAULT_CHECKPOINT_INTERVAL_MS};
use qsync_core::protocol::control::{
    ControlMessage, PROTOCOL_VERSION, ResultStatus, random_token, read_message, write_message,
};
use qsync_core::transfer::receiver::{Receiver, ReceiverOptions};
use qsync_core::{QsyncError, Result};

use crate::cli::ServerArgs;

pub fn run(args: ServerArgs) -> Result<()> {
    if !args.stdio {
        return Err(QsyncError::Config(
            "qsync server must be started with --stdio".into(),
        ));
    }

    let listener = bind_listener(args.port_range.as_deref())?;
    let port = listener
        .local_addr()
        .map_err(|err| QsyncError::Ssh(format!("get data listener address: {err}")))?
        .port();
    let token = random_token()?;

    let control = ControlReader::spawn()?;
    let mut output = BufWriter::new(std::io::stdout().lock());

    write_message(
        &mut output,
        &ControlMessage::Ready {
            protocol: PROTOCOL_VERSION,
            port,
            token: hex::encode(token),
        },
    )
    .map_err(control_io)?;
    tracing::debug!(port, "sent ready");

    let file_info = control.recv_or_error(Duration::from_secs(30), &mut output)?;
    let ControlMessage::FileInfo {
        dest_path,
        overwrite,
        file_size,
        chunk_size,
        parallel,
        source,
        ..
    } = file_info
    else {
        let err = QsyncError::Protocol("expected file_info".into());
        send_error(&mut output, &err);
        return Err(err);
    };
    tracing::debug!(
        dest = %dest_path,
        file_size,
        chunk_size,
        parallel,
        "received file_info"
    );

    let receiver = match Receiver::prepare(ReceiverOptions {
        dest_path: PathBuf::from(dest_path),
        requested_chunk_size: chunk_size,
        file_size,
        source,
        overwrite,
        parallel: parallel as usize,
        checkpoint_bytes: DEFAULT_CHECKPOINT_BYTES,
        checkpoint_interval: Duration::from_millis(DEFAULT_CHECKPOINT_INTERVAL_MS),
        accept_timeout: Duration::from_secs(60),
        idle_timeout: Duration::from_secs(60),
        token,
    }) {
        Ok(receiver) => receiver,
        Err(err) => {
            send_error(&mut output, &err);
            return Err(err);
        }
    };

    let config = receiver.config();
    tracing::debug!(
        transfer_id = %hex::encode(config.transfer_id),
        chunk_size = config.chunk_size,
        completed_chunks = config.completed_chunks(),
        "prepared receiver"
    );
    write_message(
        &mut output,
        &ControlMessage::Config {
            transfer_id: hex::encode(config.transfer_id),
            chunk_size: config.chunk_size,
            resume_bitmap: config.bitmap_hex(),
            completed_chunks: config.completed_chunks(),
        },
    )
    .map_err(control_io)?;

    tracing::debug!("accepting data connections");
    let run_stats = match receiver.run_with_cancel(listener, control.cancel()) {
        Ok(stats) => stats,
        Err(err) => {
            send_error(&mut output, &err);
            return Err(err);
        }
    };
    tracing::debug!(
        bytes = run_stats.bytes_received,
        chunks = run_stats.completed_chunks,
        "data phase complete"
    );

    let finish_message = control.recv_or_error(Duration::from_secs(60), &mut output)?;
    if !matches!(finish_message, ControlMessage::Finish) {
        let err = QsyncError::Protocol("expected finish".into());
        send_error(&mut output, &err);
        return Err(err);
    }

    let finish_stats = match receiver.finish() {
        Ok(stats) => stats,
        Err(err) => {
            send_error(&mut output, &err);
            return Err(err);
        }
    };

    let elapsed_ms = (finish_stats.elapsed + finish_stats.sync_elapsed)
        .as_millis()
        .min(u64::MAX as u128) as u64;
    write_message(
        &mut output,
        &ControlMessage::Result {
            status: ResultStatus::Ok,
            bytes_sent: finish_stats.bytes_received,
            elapsed_ms,
        },
    )
    .map_err(control_io)?;
    output
        .flush()
        .map_err(|err| QsyncError::Ssh(format!("flush control stdout: {err}")))?;

    tracing::info!(
        dest = %receiver.dest_path().display(),
        chunks = finish_stats.completed_chunks,
        bytes = finish_stats.bytes_received,
        chunks_received = run_stats.completed_chunks,
        "transfer complete"
    );
    Ok(())
}

struct ControlReader {
    rx: MpscReceiver<Result<ControlMessage>>,
    cancel: Arc<AtomicBool>,
}

impl ControlReader {
    fn spawn() -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let thread_cancel = Arc::clone(&cancel);
        thread::Builder::new()
            .name("qsync-control".into())
            .spawn(move || {
                let mut input = BufReader::new(std::io::stdin());
                loop {
                    match read_message(&mut input) {
                        Ok(Some(message)) => {
                            if tx.send(Ok(message)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            thread_cancel.store(true, Ordering::SeqCst);
                            let _ = tx.send(Err(QsyncError::DataConnection(
                                "control stdin closed".into(),
                            )));
                            break;
                        }
                        Err(err) => {
                            thread_cancel.store(true, Ordering::SeqCst);
                            let _ = tx.send(Err(control_io(err)));
                            break;
                        }
                    }
                }
            })
            .map_err(|err| QsyncError::Ssh(format!("spawn control reader: {err}")))?;
        Ok(Self { rx, cancel })
    }

    fn cancel(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.cancel)
    }

    fn recv(&self, timeout: Duration) -> Result<ControlMessage> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(message)) => Ok(message),
            Ok(Err(err)) => Err(err),
            Err(mpsc::RecvTimeoutError::Timeout) => Err(QsyncError::DataConnection(
                "timed out waiting for control message".into(),
            )),
            Err(mpsc::RecvTimeoutError::Disconnected) => Err(QsyncError::DataConnection(
                "control channel disconnected".into(),
            )),
        }
    }

    fn recv_or_error(&self, timeout: Duration, output: &mut impl Write) -> Result<ControlMessage> {
        match self.recv(timeout) {
            Ok(message) => Ok(message),
            Err(err) => {
                send_error(output, &err);
                Err(err)
            }
        }
    }
}

fn control_io(err: QsyncError) -> QsyncError {
    match err {
        QsyncError::Io(err) => QsyncError::DataConnection(format!("control channel: {err}")),
        other => other,
    }
}

fn send_error(output: &mut impl Write, err: &QsyncError) {
    let message = ControlMessage::Error {
        code: err.code().as_u32(),
        message: err.to_string(),
    };
    let _ = write_message(output, &message);
    let _ = output.flush();
}

fn bind_listener(port_range: Option<&str>) -> Result<TcpListener> {
    if let Some(range) = port_range {
        let (start, end) = parse_port_range(range)?;
        let mut last_error = None;
        for port in start..=end {
            match TcpListener::bind(("0.0.0.0", port)) {
                Ok(listener) => return Ok(listener),
                Err(err) => last_error = Some(err),
            }
        }
        return Err(QsyncError::Ssh(format!(
            "no free port in range {range}: {}",
            last_error
                .map(|err| err.to_string())
                .unwrap_or_else(|| "empty range".into())
        )));
    }
    TcpListener::bind(("0.0.0.0", 0))
        .map_err(|err| QsyncError::Ssh(format!("bind data listener: {err}")))
}

fn parse_port_range(range: &str) -> Result<(u16, u16)> {
    let (start, end) = range
        .split_once('-')
        .ok_or_else(|| QsyncError::Config("port range must be A-B".into()))?;
    let start = start
        .parse::<u16>()
        .map_err(|_| QsyncError::Config(format!("invalid port range {range:?}")))?;
    let end = end
        .parse::<u16>()
        .map_err(|_| QsyncError::Config(format!("invalid port range {range:?}")))?;
    if start == 0 || start > end {
        return Err(QsyncError::Config(format!("invalid port range {range:?}")));
    }
    Ok((start, end))
}
