//! SSH process and JSON Lines control channel.

use std::io::{BufReader, BufWriter, Write};
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver as MpscReceiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use qsync_core::protocol::control::{ControlMessage, read_message, write_message};
use qsync_core::{QsyncError, Result};

use crate::ssh::base_ssh_command;

const SSH_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

/// JSON Lines control transport shared by the SSH child channel (`qsync send`
/// and `qsync receive`) and the stdin/stdout channel (`qsync sender --stdio`).
pub trait ControlTransport {
    fn send(&mut self, message: &ControlMessage) -> Result<()>;
    fn recv(&self, timeout: Duration) -> Result<ControlMessage>;
    fn finish(&mut self) -> Result<()>;
}

pub struct ControlChannel {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: MpscReceiver<Result<ControlMessage>>,
    reader: Option<JoinHandle<()>>,
    finished: bool,
}

impl ControlChannel {
    pub fn spawn(ssh: &str, target: &str, remote_command: &str) -> Result<Self> {
        let mut child = base_ssh_command(ssh)
            .arg("--")
            .arg(target)
            .arg(remote_command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .map_err(|err| QsyncError::Ssh(format!("spawn {ssh}: {err}")))?;

        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| QsyncError::Ssh("ssh stdin is not available".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| QsyncError::Ssh("ssh stdout is not available".into()))?;

        let (tx, rx) = mpsc::channel();
        let reader = thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            loop {
                match read_message(&mut reader) {
                    Ok(Some(message)) => {
                        if tx.send(Ok(message)).is_err() {
                            break;
                        }
                    }
                    Ok(None) => {
                        let _ = tx.send(Err(QsyncError::DataConnection(
                            "control channel closed before result".into(),
                        )));
                        break;
                    }
                    Err(err) => {
                        let _ = tx.send(Err(control_error("read control stdout", err)));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            rx,
            reader: Some(reader),
            finished: false,
        })
    }

    pub fn send(&mut self, message: &ControlMessage) -> Result<()> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| QsyncError::Ssh("control stdin is closed".into()))?;
        write_message(stdin, message).map_err(|err| control_error("write control stdin", err))
    }

    pub fn recv(&self, timeout: Duration) -> Result<ControlMessage> {
        match self.rx.recv_timeout(timeout) {
            Ok(Ok(message)) => Ok(message),
            Ok(Err(err)) => Err(err),
            Err(RecvTimeoutError::Timeout) => Err(QsyncError::Ssh(
                "timed out waiting for a control message".into(),
            )),
            Err(RecvTimeoutError::Disconnected) => {
                Err(QsyncError::DataConnection("control channel closed".into()))
            }
        }
    }

    pub fn finish(&mut self) -> Result<()> {
        self.stdin.take();
        let status = match wait_child(&mut self.child, SSH_EXIT_TIMEOUT) {
            Ok(status) => status,
            Err(err) => {
                self.finished = true;
                if let Some(reader) = self.reader.take() {
                    let _ = reader.join();
                }
                return Err(err);
            }
        };
        self.finished = true;
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
        if !status.success() {
            return Err(QsyncError::Ssh(format!(
                "remote qsync exited with {status}"
            )));
        }
        Ok(())
    }
}

impl Drop for ControlChannel {
    fn drop(&mut self) {
        if !self.finished {
            self.stdin.take();
            let _ = self.child.kill();
            let _ = self.child.wait();
            self.finished = true;
        }
        if let Some(reader) = self.reader.take() {
            let _ = reader.join();
        }
    }
}

impl ControlTransport for ControlChannel {
    fn send(&mut self, message: &ControlMessage) -> Result<()> {
        ControlChannel::send(self, message)
    }

    fn recv(&self, timeout: Duration) -> Result<ControlMessage> {
        ControlChannel::recv(self, timeout)
    }

    fn finish(&mut self) -> Result<()> {
        ControlChannel::finish(self)
    }
}

/// Control channel using this process's stdin/stdout, used by the hidden
/// `qsync sender --stdio` side started over SSH by `qsync receive`. stdout is
/// reserved exclusively for JSON Lines control messages.
pub struct StdioControlChannel {
    writer: BufWriter<std::io::Stdout>,
    rx: MpscReceiver<Result<ControlMessage>>,
}

impl StdioControlChannel {
    pub fn spawn() -> Result<Self> {
        let writer = BufWriter::new(std::io::stdout());
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("qsync-stdio-control".into())
            .spawn(move || {
                let mut reader = BufReader::new(std::io::stdin());
                loop {
                    match read_message(&mut reader) {
                        Ok(Some(message)) => {
                            if tx.send(Ok(message)).is_err() {
                                break;
                            }
                        }
                        Ok(None) => {
                            let _ = tx.send(Err(QsyncError::DataConnection(
                                "control channel closed before result".into(),
                            )));
                            break;
                        }
                        Err(err) => {
                            let _ = tx.send(Err(control_error("read control stdin", err)));
                            break;
                        }
                    }
                }
            })
            .map_err(|err| QsyncError::Ssh(format!("spawn control reader: {err}")))?;
        Ok(Self { writer, rx })
    }
}

impl ControlTransport for StdioControlChannel {
    fn send(&mut self, message: &ControlMessage) -> Result<()> {
        write_message(&mut self.writer, message)
            .map_err(|err| control_error("write control stdout", err))
    }

    fn recv(&self, timeout: Duration) -> Result<ControlMessage> {
        recv_channel(&self.rx, timeout)
    }

    fn finish(&mut self) -> Result<()> {
        self.writer
            .flush()
            .map_err(|err| control_error("flush control stdout", QsyncError::Io(err)))
    }
}

fn recv_channel(
    rx: &MpscReceiver<Result<ControlMessage>>,
    timeout: Duration,
) -> Result<ControlMessage> {
    match rx.recv_timeout(timeout) {
        Ok(Ok(message)) => Ok(message),
        Ok(Err(err)) => Err(err),
        Err(RecvTimeoutError::Timeout) => Err(QsyncError::Ssh(
            "timed out waiting for a control message".into(),
        )),
        Err(RecvTimeoutError::Disconnected) => {
            Err(QsyncError::DataConnection("control channel closed".into()))
        }
    }
}

fn wait_child(child: &mut Child, timeout: Duration) -> Result<ExitStatus> {
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(QsyncError::Ssh(format!(
                        "ssh did not exit within {timeout:?} after result"
                    )));
                }
                thread::sleep(Duration::from_millis(50));
            }
            Err(err) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(QsyncError::Ssh(format!("wait for ssh: {err}")));
            }
        }
    }
}

fn control_error(action: &str, err: QsyncError) -> QsyncError {
    match err {
        QsyncError::Io(err) => QsyncError::DataConnection(format!("{action}: {err}")),
        other => other,
    }
}
