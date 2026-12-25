//! Persistent server over a local Unix control socket.
//!
//! The persistent server processes transfer sessions serially. Each session
//! binds fresh TCP and/or QUIC data-plane endpoints according to the startup
//! `--transport` setting and reuses the existing JSON Lines control protocol
//! and data plane. `qsync send --server-socket` reaches the socket through SSH
//! by running the hidden `qsync server --attach` relay. Control socket
//! operations use short plain-text lines; the transfer session after `attach`
//! uses the normal control messages.

use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::{UnixListener, UnixStream};
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use qsync_core::{QsyncError, Result};

use crate::cli::{ServerArgs, WriteMode};
use crate::server::{run_transport_session, send_error};

const OP_ATTACH: &str = "attach\n";
const OP_PING: &str = "ping\n";
const OP_STOP: &str = "stop\n";
const REPLY_PONG: &[u8] = b"pong\n";
const REPLY_STOPPING: &[u8] = b"stopping\n";
const OP_LINE_LIMIT: usize = 64;
const OP_READ_TIMEOUT: Duration = Duration::from_secs(5);
const SOCKET_POLL_INTERVAL: Duration = Duration::from_millis(10);
const START_TIMEOUT: Duration = Duration::from_secs(10);
const PING_TIMEOUT: Duration = Duration::from_millis(200);
const STOP_TIMEOUT: Duration = Duration::from_secs(60);

struct ActiveSession {
    cancel: Arc<AtomicBool>,
    shutdown: UnixStream,
    worker: JoinHandle<()>,
}

enum ControlFlow {
    Continue,
    Stop(UnixStream),
}

pub fn serve(args: ServerArgs) -> Result<()> {
    let path = socket_path(&args)?.to_path_buf();
    let (listener, mut guard) = bind_control_socket(&path)?;
    listener.set_nonblocking(true).map_err(|err| {
        QsyncError::DataConnection(format!("set control socket nonblocking: {err}"))
    })?;

    tracing::info!(socket = %path.display(), "persistent qsync server ready");
    let args = Arc::new(args);
    let mut active: Option<ActiveSession> = None;
    let mut stop_stream: Option<UnixStream> = None;

    let loop_result = loop {
        reap_finished(&mut active);
        match listener.accept() {
            Ok((stream, _)) => {
                reap_finished(&mut active);
                match handle_control_connection(stream, &args, &mut active) {
                    Ok(ControlFlow::Continue) => {}
                    Ok(ControlFlow::Stop(stream)) => {
                        stop_stream = Some(stream);
                        break Ok(());
                    }
                    Err(err) => {
                        tracing::debug!(error = %err, "control connection failed");
                    }
                }
            }
            Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(SOCKET_POLL_INTERVAL);
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                break Err(QsyncError::DataConnection(format!(
                    "accept control socket {}: {err}",
                    path.display()
                )));
            }
        }
    };

    stop_active(&mut active);
    drop(listener);
    guard.remove();
    if let Some(mut stream) = stop_stream {
        let _ = stream.write_all(REPLY_STOPPING);
        let _ = stream.flush();
        let _ = stream.shutdown(std::net::Shutdown::Both);
    }
    loop_result
}

pub fn start(args: ServerArgs) -> Result<()> {
    let path = socket_path(&args)?.to_path_buf();

    // Fail fast if a live server is already listening. A stale socket is
    // removed by the detached child when it binds.
    if let Ok(metadata) = fs::symlink_metadata(&path) {
        if !metadata.file_type().is_socket() {
            return Err(QsyncError::Config(format!(
                "control socket path {} exists and is not a Unix socket",
                path.display()
            )));
        }
    }
    match UnixStream::connect(&path) {
        Ok(_) => {
            return Err(QsyncError::Config(format!(
                "qsync server is already running at {}",
                path.display()
            )));
        }
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
            ) => {}
        Err(err) => {
            return Err(QsyncError::DataConnection(format!(
                "check control socket {}: {err}",
                path.display()
            )));
        }
    }

    let exe = std::env::current_exe()
        .map_err(|err| QsyncError::Internal(format!("resolve qsync executable: {err}")))?;
    let mut command = start_command(&exe, &args, &path);

    // SAFETY: `setsid` is async-signal-safe and detaches the child from the
    // SSH session so the server survives the launching command exiting.
    unsafe {
        command.pre_exec(|| {
            if libc::setsid() == -1 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }

    let mut child = command.spawn().map_err(|err| {
        QsyncError::DataConnection(format!("spawn persistent qsync server: {err}"))
    })?;
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if let Ok(Some(status)) = child.try_wait() {
            return Err(QsyncError::DataConnection(format!(
                "persistent qsync server exited during startup with {status}"
            )));
        }
        if ping_socket(&path, PING_TIMEOUT).is_ok() {
            println!(
                "qsync server started: pid={} socket={}",
                child.id(),
                path.display()
            );
            return Ok(());
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(QsyncError::DataConnection(format!(
                "timed out waiting for persistent qsync server at {}",
                path.display()
            )));
        }
        thread::sleep(SOCKET_POLL_INTERVAL);
    }
}

fn start_command(exe: &Path, args: &ServerArgs, path: &Path) -> Command {
    let mut command = Command::new(exe);
    command.arg("server").arg("--control-socket").arg(path);
    command.arg("--transport").arg(args.transport.as_str());
    command
        .arg("--checkpoint-bytes")
        .arg(format!("{}B", args.checkpoint_bytes));
    command
        .arg("--checkpoint-interval")
        .arg(format!("{}ms", args.checkpoint_interval.as_millis()));
    command
        .arg("--idle-timeout")
        .arg(format!("{}ms", args.idle_timeout.as_millis()));
    command
        .arg("--quic-connections")
        .arg(args.quic_connections.to_string());
    command
        .arg("--quic-udp-buffer")
        .arg(format!("{}B", args.quic_udp_buffer));
    if let Some(size) = args.tcp_socket_buffer {
        command.arg("--tcp-socket-buffer").arg(format!("{size}B"));
    }
    if args.write_mode == WriteMode::Direct {
        command.arg("--write-mode").arg(args.write_mode.as_str());
    }
    if let Some(range) = &args.port_range {
        command.arg("--port-range").arg(range);
    }
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    command
}

pub fn stop(args: &ServerArgs) -> Result<()> {
    let path = socket_path(args)?;
    let mut stream = UnixStream::connect(path).map_err(|err| {
        QsyncError::DataConnection(format!(
            "connect qsync control socket {}: {err}",
            path.display()
        ))
    })?;
    stream
        .set_read_timeout(Some(STOP_TIMEOUT))
        .and_then(|_| stream.set_write_timeout(Some(STOP_TIMEOUT)))
        .map_err(|err| QsyncError::DataConnection(format!("set control socket timeout: {err}")))?;
    stream
        .write_all(OP_STOP.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|err| {
            QsyncError::DataConnection(format!(
                "send stop to qsync control socket {}: {err}",
                path.display()
            ))
        })?;

    let mut reply = Vec::new();
    let mut buffer = [0u8; 64];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                reply.extend_from_slice(&buffer[..n]);
                if reply.ends_with(b"\n") || reply.len() >= buffer.len() {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(QsyncError::DataConnection(format!(
                    "read stop reply from qsync control socket {}: {err}",
                    path.display()
                )));
            }
        }
    }
    if reply != REPLY_STOPPING {
        return Err(QsyncError::DataConnection(format!(
            "unexpected stop reply from qsync control socket {}",
            path.display()
        )));
    }
    println!("qsync server stopped: {}", path.display());
    Ok(())
}

pub fn attach(args: &ServerArgs) -> Result<()> {
    let path = socket_path(args)?;
    let mut stream = UnixStream::connect(path).map_err(|err| {
        QsyncError::DataConnection(format!(
            "connect qsync control socket {}: {err}",
            path.display()
        ))
    })?;
    stream
        .write_all(OP_ATTACH.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|err| {
            QsyncError::DataConnection(format!(
                "send attach to qsync control socket {}: {err}",
                path.display()
            ))
        })?;

    let mut writer = stream
        .try_clone()
        .map_err(|err| QsyncError::DataConnection(format!("clone qsync control socket: {err}")))?;
    let _stdin_thread = thread::Builder::new()
        .name("qsync-attach-stdin".into())
        .spawn(move || {
            let mut stdin = io::stdin();
            let mut buffer = [0u8; 64 * 1024];
            loop {
                match stdin.read(&mut buffer) {
                    Ok(0) => break,
                    Ok(n) => {
                        if writer.write_all(&buffer[..n]).is_err() {
                            break;
                        }
                    }
                    Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            let _ = writer.shutdown(std::net::Shutdown::Write);
        })
        .map_err(|err| QsyncError::Internal(format!("spawn attach stdin relay: {err}")))?;

    let mut stdout = io::stdout().lock();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        match stream.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => {
                stdout.write_all(&buffer[..n]).map_err(|err| {
                    QsyncError::DataConnection(format!("write control stdout: {err}"))
                })?;
                stdout.flush().map_err(|err| {
                    QsyncError::DataConnection(format!("flush control stdout: {err}"))
                })?;
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(QsyncError::DataConnection(format!(
                    "read qsync control socket {}: {err}",
                    path.display()
                )));
            }
        }
    }
    Ok(())
}

fn socket_path(args: &ServerArgs) -> Result<&Path> {
    args.control_socket
        .as_deref()
        .ok_or_else(|| QsyncError::Config("--control-socket is required".into()))
}

fn handle_control_connection(
    mut stream: UnixStream,
    args: &Arc<ServerArgs>,
    active: &mut Option<ActiveSession>,
) -> Result<ControlFlow> {
    stream
        .set_nonblocking(false)
        .map_err(|err| QsyncError::DataConnection(format!("set control socket blocking: {err}")))?;
    let op = read_op_line(&mut stream)?;
    match op.as_str() {
        "ping" => {
            write_reply(&mut stream, REPLY_PONG)?;
            Ok(ControlFlow::Continue)
        }
        "stop" => Ok(ControlFlow::Stop(stream)),
        "attach" => {
            reap_finished(active);
            if active.is_some() {
                let err = QsyncError::DataConnection(
                    "qsync persistent server is busy: another transfer is active; retry after it finishes"
                        .into(),
                );
                send_error(&mut stream, &err);
                let _ = stream.shutdown(std::net::Shutdown::Both);
                return Ok(ControlFlow::Continue);
            }
            spawn_session(stream, args, active)?;
            Ok(ControlFlow::Continue)
        }
        other => Err(QsyncError::Protocol(format!(
            "unknown control operation {other:?}"
        ))),
    }
}

fn spawn_session(
    stream: UnixStream,
    args: &Arc<ServerArgs>,
    active: &mut Option<ActiveSession>,
) -> Result<()> {
    let writer = stream
        .try_clone()
        .map_err(|err| QsyncError::DataConnection(format!("clone control socket: {err}")))?;
    let worker_shutdown = stream
        .try_clone()
        .map_err(|err| QsyncError::DataConnection(format!("clone control socket: {err}")))?;
    let active_shutdown = stream
        .try_clone()
        .map_err(|err| QsyncError::DataConnection(format!("clone control socket: {err}")))?;
    let cancel = Arc::new(AtomicBool::new(false));
    let worker_args = Arc::clone(args);
    let worker_cancel = Arc::clone(&cancel);
    let worker = thread::Builder::new()
        .name("qsync-session".into())
        .spawn(move || {
            worker_main(worker_args, stream, writer, worker_shutdown, worker_cancel);
        })
        .map_err(|err| QsyncError::Internal(format!("spawn transfer session thread: {err}")))?;
    *active = Some(ActiveSession {
        cancel,
        shutdown: active_shutdown,
        worker,
    });
    Ok(())
}

fn worker_main(
    args: Arc<ServerArgs>,
    reader: UnixStream,
    writer: UnixStream,
    shutdown: UnixStream,
    cancel: Arc<AtomicBool>,
) {
    let result = run_socket_session(&args, reader, writer, cancel);
    if let Err(err) = &result {
        tracing::debug!(error = %err, "persistent transfer session ended with error");
    }
    // Shut down the socket before dropping clones so the attach relay sees
    // EOF even while the control reader thread is still unwinding.
    let _ = shutdown.shutdown(std::net::Shutdown::Both);
}

fn run_socket_session(
    args: &ServerArgs,
    reader: UnixStream,
    writer: UnixStream,
    cancel: Arc<AtomicBool>,
) -> Result<()> {
    let mut output = std::io::BufWriter::new(writer);
    run_transport_session(args, reader, &mut output, cancel)
}

fn reap_finished(active: &mut Option<ActiveSession>) {
    if active
        .as_ref()
        .is_some_and(|session| session.worker.is_finished())
    {
        if let Some(session) = active.take() {
            if session.worker.join().is_err() {
                tracing::error!("transfer session thread panicked");
            }
        }
    }
}

fn stop_active(active: &mut Option<ActiveSession>) {
    if let Some(session) = active.take() {
        session.cancel.store(true, Ordering::SeqCst);
        let _ = session.shutdown.shutdown(std::net::Shutdown::Both);
        if session.worker.join().is_err() {
            tracing::error!("transfer session thread panicked");
        }
    }
}

fn read_op_line(stream: &mut UnixStream) -> Result<String> {
    stream
        .set_read_timeout(Some(OP_READ_TIMEOUT))
        .map_err(|err| QsyncError::DataConnection(format!("set control read timeout: {err}")))?;
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        match stream.read(&mut byte) {
            Ok(0) => {
                return Err(QsyncError::DataConnection(
                    "control socket closed before operation".into(),
                ));
            }
            Ok(_) => {
                if byte[0] == b'\n' {
                    break;
                }
                if byte[0] == b'\r' {
                    continue;
                }
                line.push(byte[0]);
                if line.len() > OP_LINE_LIMIT {
                    return Err(QsyncError::Protocol(
                        "control operation line is too long".into(),
                    ));
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => {
                return Err(QsyncError::DataConnection(format!(
                    "read control operation: {err}"
                )));
            }
        }
    }
    stream
        .set_read_timeout(None)
        .map_err(|err| QsyncError::DataConnection(format!("clear control read timeout: {err}")))?;
    String::from_utf8(line)
        .map_err(|_| QsyncError::Protocol("control operation is not valid UTF-8".into()))
}

fn write_reply(stream: &mut UnixStream, reply: &[u8]) -> Result<()> {
    stream
        .write_all(reply)
        .and_then(|_| stream.flush())
        .map_err(|err| QsyncError::DataConnection(format!("write control socket reply: {err}")))
}

fn ping_socket(path: &Path, timeout: Duration) -> Result<()> {
    let mut stream = UnixStream::connect(path).map_err(|err| {
        QsyncError::DataConnection(format!(
            "connect qsync control socket {}: {err}",
            path.display()
        ))
    })?;
    stream
        .set_read_timeout(Some(timeout))
        .and_then(|_| stream.set_write_timeout(Some(timeout)))
        .map_err(|err| QsyncError::DataConnection(format!("set control socket timeout: {err}")))?;
    stream
        .write_all(OP_PING.as_bytes())
        .and_then(|_| stream.flush())
        .map_err(|err| QsyncError::DataConnection(format!("send ping: {err}")))?;
    let mut buffer = [0u8; 16];
    let mut received = 0;
    loop {
        match stream.read(&mut buffer[received..]) {
            Ok(0) => break,
            Ok(n) => {
                received += n;
                if buffer[..received].ends_with(b"\n") || received == buffer.len() {
                    break;
                }
            }
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err) => return Err(QsyncError::DataConnection(format!("read pong: {err}"))),
        }
    }
    if &buffer[..received] == REPLY_PONG {
        Ok(())
    } else {
        Err(QsyncError::DataConnection(
            "unexpected ping reply from qsync control socket".into(),
        ))
    }
}

fn prepare_socket_path(path: &Path) -> Result<()> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            if !metadata.file_type().is_socket() {
                return Err(QsyncError::Config(format!(
                    "control socket path {} exists and is not a Unix socket",
                    path.display()
                )));
            }
            match UnixStream::connect(path) {
                Ok(stream) => {
                    drop(stream);
                    Err(QsyncError::Config(format!(
                        "qsync server is already running at {}",
                        path.display()
                    )))
                }
                Err(err) if err.kind() == io::ErrorKind::ConnectionRefused => {
                    tracing::debug!(socket = %path.display(), "removing stale control socket");
                    fs::remove_file(path).map_err(|err| {
                        QsyncError::DataConnection(format!(
                            "remove stale control socket {}: {err}",
                            path.display()
                        ))
                    })
                }
                Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
                Err(err) => Err(QsyncError::DataConnection(format!(
                    "check control socket {}: {err}",
                    path.display()
                ))),
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(QsyncError::DataConnection(format!(
            "stat control socket {}: {err}",
            path.display()
        ))),
    }
}

fn bind_control_socket(path: &Path) -> Result<(UnixListener, SocketGuard)> {
    prepare_socket_path(path)?;
    let listener = UnixListener::bind(path).map_err(|err| {
        QsyncError::DataConnection(format!("bind control socket {}: {err}", path.display()))
    })?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).map_err(|err| {
        QsyncError::DataConnection(format!(
            "set control socket permissions {}: {err}",
            path.display()
        ))
    })?;
    Ok((
        listener,
        SocketGuard {
            path: Some(path.to_path_buf()),
        },
    ))
}

struct SocketGuard {
    path: Option<PathBuf>,
}

impl SocketGuard {
    fn remove(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = fs::remove_file(path);
        }
    }
}

impl Drop for SocketGuard {
    fn drop(&mut self) {
        self.remove();
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser;

    use super::*;
    use crate::cli::{Cli, Command as CliCommand};

    fn parse_server(args: &[&str]) -> ServerArgs {
        let mut argv = vec!["qsync", "server"];
        argv.extend_from_slice(args);
        let cli = Cli::try_parse_from(argv).unwrap();
        match cli.command {
            CliCommand::Server(args) => args,
            _ => panic!("expected server command"),
        }
    }

    fn command_args(command: &Command) -> Vec<String> {
        command
            .get_args()
            .map(|arg| arg.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn start_command_forwards_direct_write_mode_only() {
        let args = parse_server(&[
            "--control-socket",
            "/tmp/qsync.sock",
            "--start",
            "--write-mode",
            "direct",
        ]);
        let command = start_command(
            Path::new("/usr/bin/qsync"),
            &args,
            Path::new("/tmp/qsync.sock"),
        );
        let argv = command_args(&command);
        assert!(
            argv.windows(2)
                .any(|pair| pair[0] == "--write-mode" && pair[1] == "direct"),
            "args={argv:?}"
        );

        let args = parse_server(&["--control-socket", "/tmp/qsync.sock", "--start"]);
        let command = start_command(
            Path::new("/usr/bin/qsync"),
            &args,
            Path::new("/tmp/qsync.sock"),
        );
        let argv = command_args(&command);
        assert!(
            !argv.iter().any(|arg| arg == "--write-mode"),
            "args={argv:?}"
        );
    }
}
