//! SSH process and JSON Lines control channel.

use std::io::BufReader;
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::sync::mpsc::{self, Receiver as MpscReceiver, RecvTimeoutError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use qsync_core::protocol::control::{ControlMessage, read_message, write_message};
use qsync_core::{QsyncError, Result};

const SSH_EXIT_TIMEOUT: Duration = Duration::from_secs(10);

pub struct ControlChannel {
    child: Child,
    stdin: Option<ChildStdin>,
    rx: MpscReceiver<Result<ControlMessage>>,
    reader: Option<JoinHandle<()>>,
    finished: bool,
}

impl ControlChannel {
    pub fn spawn(ssh: &str, target: &str, remote_command: &str) -> Result<Self> {
        let mut child = Command::new(ssh)
            .arg("-o")
            .arg("BatchMode=yes")
            // Keep the idle control channel alive during slow data phases;
            // NAT/firewall idle timeouts otherwise close it before finish.
            .arg("-o")
            .arg("ServerAliveInterval=15")
            .arg("-o")
            .arg("ServerAliveCountMax=4")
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
