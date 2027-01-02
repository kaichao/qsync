//! Shared helpers for the qsync end-to-end tests.

pub(crate) use std::collections::HashMap;
pub(crate) use std::fs;
pub(crate) use std::io::{BufReader, Read, Write};
pub(crate) use std::net::{
    Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket,
};
pub(crate) use std::os::unix::fs::PermissionsExt;
pub(crate) use std::os::unix::net::{UnixListener, UnixStream};
pub(crate) use std::path::{Path, PathBuf};
pub(crate) use std::process::{Child, Command, Stdio};
pub(crate) use std::sync::atomic::{AtomicBool, Ordering};
pub(crate) use std::sync::{Arc, Mutex};
pub(crate) use std::thread::{self, JoinHandle};
pub(crate) use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

pub(crate) use qsync_core::checkpoint::{SourceIdentity, TransferMeta};
pub(crate) use qsync_core::checksum::{ChunkHasher, frame_checksum};
pub(crate) use qsync_core::chunk::ChunkPlan;
pub(crate) use qsync_core::protocol::control::{ControlMessage, PROTOCOL_VERSION, read_message};
pub(crate) use qsync_core::protocol::frame::MAX_FRAME_PAYLOAD;

pub(crate) fn temp_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("qsync-e2e-test-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    path
}

pub(crate) fn write_pattern(path: &Path, size: usize) {
    let mut data = vec![0u8; size];
    let mut state = 0x9e37_79b9_7f4a_7c15u64;
    for byte in &mut data {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = (state >> 24) as u8;
    }
    fs::write(path, data).unwrap();
}

pub(crate) fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

pub(crate) fn write_tunnel_forwarder(dir: &Path) -> PathBuf {
    let helper = dir.join("fake_ssh_forwarder.py");
    fs::write(
        &helper,
        r#"import os
import socket
import sys
import threading
import time


def relay(src, dst):
    try:
        while True:
            data = src.recv(65536)
            if not data:
                break
            dst.sendall(data)
    except OSError:
        pass
    finally:
        try:
            dst.shutdown(socket.SHUT_WR)
        except OSError:
            pass


def handle(client, remote_addr, deny):
    if deny:
        client.close()
        return
    try:
        peer = socket.create_connection(remote_addr)
    except OSError:
        client.close()
        return
    try:
        client.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
        peer.setsockopt(socket.IPPROTO_TCP, socket.TCP_NODELAY, 1)
    except OSError:
        pass
    thread = threading.Thread(target=relay, args=(peer, client), daemon=True)
    thread.start()
    relay(client, peer)
    thread.join()
    client.close()
    peer.close()


def main():
    parts = sys.argv[1].split(":")
    if len(parts) != 4:
        sys.exit(2)
    local_host, local_port, remote_host, remote_port = parts
    delay = float(os.environ.get("QSYNC_FAKE_SSH_TUNNEL_DELAY", "0"))
    if delay > 0:
        time.sleep(delay)
    deny = bool(os.environ.get("QSYNC_FAKE_SSH_DENY_FORWARD"))
    accept_log = os.environ.get("QSYNC_FAKE_SSH_ACCEPT_LOG")
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((local_host, int(local_port)))
    listener.listen(128)
    remote_addr = (remote_host, int(remote_port))
    while True:
        client, _ = listener.accept()
        if accept_log:
            with open(accept_log, "a", encoding="utf-8") as log_file:
                log_file.write(f"{local_port}\n")
        threading.Thread(
            target=handle,
            args=(client, remote_addr, deny),
            daemon=True,
        ).start()


if __name__ == "__main__":
    main()
"#,
    )
    .unwrap();
    helper
}

pub(crate) fn fake_ssh(dir: &Path) -> PathBuf {
    let forwarder = write_tunnel_forwarder(dir);
    let fake_ssh = dir.join("ssh");
    let script = format!(
        r#"#!/bin/sh
if [ -n "${{QSYNC_FAKE_SSH_LOG:-}}" ]; then
    printf '%s\t%s\n' "$$" "$*" >> "$QSYNC_FAKE_SSH_LOG"
fi
no_command=0
forward=""
reverse=""
exit_on_forward=0
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o)
            case "$2" in
                ExitOnForwardFailure=yes) exit_on_forward=1 ;;
            esac
            shift 2
            ;;
        -N)
            no_command=1
            shift
            ;;
        -L)
            forward="$2"
            shift 2
            ;;
        -R)
            reverse="$2"
            shift 2
            ;;
        --)
            shift
            break
            ;;
        *)
            shift
            ;;
    esac
done
if [ "$no_command" = "1" ]; then
    if [ -n "$forward" ]; then
        if [ -n "${{QSYNC_FAKE_SSH_TUNNEL_EXIT:-}}" ]; then
            exit "${{QSYNC_FAKE_SSH_TUNNEL_EXIT}}"
        fi
        if [ -n "${{QSYNC_FAKE_SSH_FORWARD_FAIL_FILE:-}}" ]; then
            count=0
            if [ -f "$QSYNC_FAKE_SSH_FORWARD_FAIL_FILE" ]; then
                count=$(cat "$QSYNC_FAKE_SSH_FORWARD_FAIL_FILE")
            fi
            count=$((count + 1))
            printf '%s' "$count" > "$QSYNC_FAKE_SSH_FORWARD_FAIL_FILE"
            fail=0
            if [ -n "${{QSYNC_FAKE_SSH_FORWARD_FAIL_AT:-}}" ] && [ "$count" = "$QSYNC_FAKE_SSH_FORWARD_FAIL_AT" ]; then
                fail=1
            fi
            if [ -n "${{QSYNC_FAKE_SSH_FORWARD_FAIL_FROM:-}}" ] && [ "$count" -ge "$QSYNC_FAKE_SSH_FORWARD_FAIL_FROM" ]; then
                fail=1
            fi
            if [ "$fail" = "1" ]; then
                printf 'Error: cannot bind local port for forwarding\n' >&2
                exit 255
            fi
        fi
        exec python3 {forwarder} "$forward"
    fi
    if [ -n "$reverse" ]; then
        port=$(printf '%s' "$reverse" | cut -d: -f2)
        if [ -n "${{QSYNC_FAKE_SSH_DENY_REMOTE_FORWARD:-}}" ]; then
            printf 'Error: remote port forwarding failed for listen port %s\n' "$port" >&2
            exit 255
        fi
        if [ -n "${{QSYNC_FAKE_SSH_EXTRA_EXIT:-}}" ]; then
            exit "${{QSYNC_FAKE_SSH_EXTRA_EXIT}}"
        fi
        if [ -n "${{QSYNC_FAKE_SSH_EXTRA_FAIL_FILE:-}}" ]; then
            count=0
            if [ -f "$QSYNC_FAKE_SSH_EXTRA_FAIL_FILE" ]; then
                count=$(cat "$QSYNC_FAKE_SSH_EXTRA_FAIL_FILE")
            fi
            count=$((count + 1))
            printf '%s' "$count" > "$QSYNC_FAKE_SSH_EXTRA_FAIL_FILE"
            if [ "$count" = "1" ]; then
                printf 'Error: remote port forwarding failed for listen port %s\n' "$port" >&2
                exit 255
            fi
        fi
        exec python3 {forwarder} "$reverse"
    fi
    exit 1
fi
if [ -n "$reverse" ]; then
    if [ -n "${{QSYNC_FAKE_SSH_DENY_REMOTE_FORWARD:-}}" ]; then
        port=$(printf '%s' "$reverse" | cut -d: -f2)
        printf 'Error: remote port forwarding failed for listen port %s\n' "$port" >&2
        if [ "$exit_on_forward" = "1" ]; then
            exit 255
        fi
        shift
        sh -c "$*"
        exit $?
    fi
    if [ -n "${{QSYNC_FAKE_SSH_REVERSE_FAIL_FILE:-}}" ]; then
        count=0
        if [ -f "$QSYNC_FAKE_SSH_REVERSE_FAIL_FILE" ]; then
            count=$(cat "$QSYNC_FAKE_SSH_REVERSE_FAIL_FILE")
        fi
        count=$((count + 1))
        printf '%s' "$count" > "$QSYNC_FAKE_SSH_REVERSE_FAIL_FILE"
        if [ "$count" = "1" ]; then
            port=$(printf '%s' "$reverse" | cut -d: -f2)
            printf 'Error: remote port forwarding failed for listen port %s\n' "$port" >&2
            exit 255
        fi
    fi
    python3 {forwarder} "$reverse" &
    forwarder_pid=$!
    trap 'kill "$forwarder_pid" 2>/dev/null' EXIT INT TERM
    shift
    sh -c "$*"
    status=$?
    kill "$forwarder_pid" 2>/dev/null
    wait "$forwarder_pid" 2>/dev/null
    trap - EXIT INT TERM
    exit "$status"
fi
shift
exec sh -c "$*"
"#,
        forwarder = shell_quote(forwarder.to_str().unwrap())
    );
    fs::write(&fake_ssh, script).unwrap();
    let mut permissions = fs::metadata(&fake_ssh).unwrap().permissions();
    permissions.set_mode(0o755);
    fs::set_permissions(&fake_ssh, permissions).unwrap();
    fake_ssh
}

#[derive(Clone)]
pub(crate) struct FakeSocks5Options {
    auth: Option<(String, String)>,
    reject: bool,
}

pub(crate) struct FakeSocks5 {
    address: SocketAddr,
    targets: Arc<Mutex<Vec<(String, u16)>>>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl FakeSocks5 {
    pub(crate) fn start() -> Self {
        Self::start_with(FakeSocks5Options {
            auth: None,
            reject: false,
        })
    }

    pub(crate) fn start_authenticated(username: &str, password: &str) -> Self {
        Self::start_with(FakeSocks5Options {
            auth: Some((username.to_string(), password.to_string())),
            reject: false,
        })
    }

    pub(crate) fn start_rejecting() -> Self {
        Self::start_with(FakeSocks5Options {
            auth: None,
            reject: true,
        })
    }

    pub(crate) fn start_with(options: FakeSocks5Options) -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let address = listener.local_addr().unwrap();
        let targets = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let targets_for_thread = Arc::clone(&targets);
        let stop_for_thread = Arc::clone(&stop);
        let accept_thread = thread::spawn(move || {
            while !stop_for_thread.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let targets = Arc::clone(&targets_for_thread);
                        let options = options.clone();
                        thread::spawn(move || handle_fake_socks5(stream, options, targets));
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            address,
            targets,
            stop,
            accept_thread: Some(accept_thread),
        }
    }

    pub(crate) fn address(&self) -> String {
        self.address.to_string()
    }

    pub(crate) fn targets(&self) -> Vec<(String, u16)> {
        self.targets.lock().unwrap().clone()
    }
}

impl Drop for FakeSocks5 {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.accept_thread.take() {
            thread.join().unwrap();
        }
    }
}

pub(crate) fn handle_fake_socks5(
    mut client: TcpStream,
    options: FakeSocks5Options,
    targets: Arc<Mutex<Vec<(String, u16)>>>,
) {
    let _ = client.set_nonblocking(false);
    let mut greeting = [0u8; 2];
    if client.read_exact(&mut greeting).is_err() || greeting[0] != 5 {
        return;
    }
    let mut methods = vec![0u8; usize::from(greeting[1])];
    if client.read_exact(&mut methods).is_err() {
        return;
    }

    if let Some((expected_user, expected_password)) = &options.auth {
        if !methods.contains(&0x02) {
            let _ = client.write_all(&[5, 0xff]);
            return;
        }
        if client.write_all(&[5, 0x02]).is_err() {
            return;
        }
        let mut auth_header = [0u8; 2];
        if client.read_exact(&mut auth_header).is_err() || auth_header[0] != 1 {
            return;
        }
        let mut username = vec![0u8; usize::from(auth_header[1])];
        if client.read_exact(&mut username).is_err() {
            return;
        }
        let mut password_length = [0u8; 1];
        if client.read_exact(&mut password_length).is_err() {
            return;
        }
        let mut password = vec![0u8; usize::from(password_length[0])];
        if client.read_exact(&mut password).is_err() {
            return;
        }
        let ok = username == expected_user.as_bytes() && password == expected_password.as_bytes();
        let status = u8::from(!ok);
        if client.write_all(&[1, status]).is_err() || !ok {
            return;
        }
    } else {
        if !methods.contains(&0x00) {
            let _ = client.write_all(&[5, 0xff]);
            return;
        }
        if client.write_all(&[5, 0x00]).is_err() {
            return;
        }
    }

    let mut request_header = [0u8; 4];
    if client.read_exact(&mut request_header).is_err() {
        return;
    }
    if request_header[0] != 5 || request_header[1] != 1 {
        let _ = client.write_all(&[5, 0x07, 0, 1, 0, 0, 0, 0, 0, 0]);
        return;
    }
    let target_host = match request_header[3] {
        0x01 => {
            let mut octets = [0u8; 4];
            if client.read_exact(&mut octets).is_err() {
                return;
            }
            Ipv4Addr::from(octets).to_string()
        }
        0x04 => {
            let mut octets = [0u8; 16];
            if client.read_exact(&mut octets).is_err() {
                return;
            }
            Ipv6Addr::from(octets).to_string()
        }
        0x03 => {
            let mut length = [0u8; 1];
            if client.read_exact(&mut length).is_err() {
                return;
            }
            let mut host = vec![0u8; usize::from(length[0])];
            if client.read_exact(&mut host).is_err() {
                return;
            }
            String::from_utf8_lossy(&host).into_owned()
        }
        _ => {
            let _ = client.write_all(&[5, 0x08, 0, 1, 0, 0, 0, 0, 0, 0]);
            return;
        }
    };
    let mut port_bytes = [0u8; 2];
    if client.read_exact(&mut port_bytes).is_err() {
        return;
    }
    let target_port = u16::from_be_bytes(port_bytes);
    targets
        .lock()
        .unwrap()
        .push((target_host.clone(), target_port));

    if options.reject {
        let _ = client.write_all(&[5, 0x02, 0, 1, 0, 0, 0, 0, 0, 0]);
        return;
    }
    let peer = match TcpStream::connect((target_host.as_str(), target_port)) {
        Ok(peer) => peer,
        Err(_) => {
            let _ = client.write_all(&[5, 0x05, 0, 1, 0, 0, 0, 0, 0, 0]);
            return;
        }
    };
    if client.write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0]).is_err() {
        return;
    }
    relay_fake_socks5(client, peer);
}

pub(crate) fn relay_fake_socks5(client: TcpStream, peer: TcpStream) {
    let mut client_reader = match client.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };
    let mut peer_writer = match peer.try_clone() {
        Ok(stream) => stream,
        Err(_) => return,
    };
    let upstream = thread::spawn(move || {
        let _ = std::io::copy(&mut client_reader, &mut peer_writer);
        let _ = peer_writer.shutdown(Shutdown::Write);
    });
    let mut peer_reader = peer;
    let mut client_writer = client;
    let _ = std::io::copy(&mut peer_reader, &mut client_writer);
    let _ = client_writer.shutdown(Shutdown::Write);
    let _ = upstream.join();
}

pub(crate) fn strip_ansi(text: &str) -> String {
    let mut output = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\x1b' && chars.peek() == Some(&'[') {
            chars.next();
            for code in chars.by_ref() {
                if code.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            output.push(ch);
        }
    }
    output
}

pub(crate) fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

pub(crate) fn chunk_hash(data: &[u8]) -> [u8; 32] {
    let mut hasher = ChunkHasher::new();
    for payload in data.chunks(MAX_FRAME_PAYLOAD) {
        hasher.update_frame(&frame_checksum(payload));
    }
    hasher.finalize()
}

pub(crate) fn write_partial_meta(source: &Path, dest: &Path, chunk_size: u32, committed: &[u64]) {
    let data = fs::read(source).unwrap();
    let metadata = fs::metadata(source).unwrap();
    let identity = SourceIdentity::from_metadata(&metadata).unwrap();
    let plan = ChunkPlan::new(data.len() as u64, chunk_size).unwrap();
    let mut meta = TransferMeta::new([0x6b; 16], plan, identity).unwrap();
    for &id in committed {
        let chunk = plan.chunk(id).unwrap();
        let start = chunk.offset as usize;
        let end = start + chunk.length as usize;
        meta.set_chunk_committed(id, chunk_hash(&data[start..end]))
            .unwrap();
    }
    fs::write(sidecar(dest, ".qsync.meta"), meta.encode().unwrap()).unwrap();
}

pub(crate) fn write_complete_meta(source: &Path, dest: &Path, chunk_size: u32) {
    let data = fs::read(source).unwrap();
    let metadata = fs::metadata(source).unwrap();
    let identity = SourceIdentity::from_metadata(&metadata).unwrap();
    let plan = ChunkPlan::new(data.len() as u64, chunk_size).unwrap();
    let mut meta = TransferMeta::new([0x5a; 16], plan, identity).unwrap();
    for chunk in plan.iter() {
        let start = chunk.offset as usize;
        let end = start + chunk.length as usize;
        meta.set_chunk_committed(chunk.id, chunk_hash(&data[start..end]))
            .unwrap();
    }
    fs::write(sidecar(dest, ".qsync.meta"), meta.encode().unwrap()).unwrap();
}

pub(crate) fn run_send(
    dir: &Path,
    source: &Path,
    dest: &Path,
    fake_ssh: &Path,
) -> std::process::Output {
    let destination = format!("fake@127.0.0.1:{}", dest.display());
    Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &destination,
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
        ])
        .output()
        .unwrap()
}

pub(crate) fn send_command(
    dir: &Path,
    source: &Path,
    destination: &str,
    fake_ssh: &Path,
    extra_args: &[&str],
) -> Command {
    send_command_with_parallel(dir, source, destination, fake_ssh, 2, extra_args)
}

pub(crate) fn send_command_with_parallel(
    dir: &Path,
    source: &Path,
    destination: &str,
    fake_ssh: &Path,
    parallel: usize,
    extra_args: &[&str],
) -> Command {
    let parallel = parallel.to_string();
    let mut command = Command::new(env!("CARGO_BIN_EXE_qsync"));
    command.current_dir(dir).args([
        "send",
        source.to_str().unwrap(),
        destination,
        "--ssh",
        fake_ssh.to_str().unwrap(),
        "--remote-bin",
        env!("CARGO_BIN_EXE_qsync"),
        "--parallel",
        &parallel,
        "--chunk-size",
        "4MiB",
    ]);
    command.args(extra_args);
    command
}

pub(crate) fn receive_command(
    dir: &Path,
    source: &Path,
    destination: &Path,
    fake_ssh: &Path,
    extra_args: &[&str],
) -> Command {
    receive_command_with_parallel(dir, source, destination, fake_ssh, 2, extra_args)
}

pub(crate) fn receive_command_with_parallel(
    dir: &Path,
    source: &Path,
    destination: &Path,
    fake_ssh: &Path,
    parallel: usize,
    extra_args: &[&str],
) -> Command {
    let remote_source = format!("fake@127.0.0.1:{}", source.display());
    let parallel = parallel.to_string();
    let mut command = Command::new(env!("CARGO_BIN_EXE_qsync"));
    command.current_dir(dir).args([
        "receive",
        &remote_source,
        destination.to_str().unwrap(),
        "--ssh",
        fake_ssh.to_str().unwrap(),
        "--remote-bin",
        env!("CARGO_BIN_EXE_qsync"),
        "--parallel",
        &parallel,
        "--chunk-size",
        "4MiB",
    ]);
    command.args(extra_args);
    command
}

pub(crate) fn reported_sent_elapsed(stderr: &str) -> f64 {
    let line = stderr
        .lines()
        .rev()
        .find(|line| line.contains("qsync: sent "))
        .unwrap_or_else(|| panic!("missing sender summary in stderr:\n{stderr}"));
    let after = line
        .split(" in ")
        .nth(1)
        .unwrap_or_else(|| panic!("malformed sender summary: {line}"));
    let seconds = after
        .split('s')
        .next()
        .unwrap_or_else(|| panic!("malformed sender summary time: {line}"));
    seconds
        .trim()
        .parse()
        .unwrap_or_else(|_| panic!("invalid sender summary time: {line}"))
}

pub(crate) fn ssh_log_lines(path: &Path) -> Vec<(i32, String)> {
    fs::read_to_string(path)
        .unwrap_or_default()
        .lines()
        .map(|line| {
            let (pid, args) = line
                .split_once('\t')
                .unwrap_or_else(|| panic!("malformed fake ssh log line: {line}"));
            (
                pid.parse()
                    .unwrap_or_else(|_| panic!("bad pid in log line: {line}")),
                args.to_string(),
            )
        })
        .collect()
}

pub(crate) fn is_tunnel_invocation(args: &str) -> bool {
    args.contains(" -N ") && args.contains(" -L 127.0.0.1:")
}

pub(crate) fn is_reverse_carrier_invocation(args: &str) -> bool {
    args.contains(" -N ") && args.contains(" -R 127.0.0.1:")
}

pub(crate) fn is_primary_receive_invocation(args: &str) -> bool {
    args.contains(" sender --stdio --source ")
}

pub(crate) fn primary_receive_args(lines: &[(i32, String)]) -> &str {
    let primaries: Vec<_> = lines
        .iter()
        .filter(|(_, args)| is_primary_receive_invocation(args))
        .collect();
    assert_eq!(
        primaries.len(),
        1,
        "expected one primary receive SSH: {lines:?}"
    );
    &primaries[0].1
}

pub(crate) fn connect_ports_from_args(args: &str) -> Vec<u16> {
    args.split("--connect '127.0.0.1:")
        .skip(1)
        .map(|rest| {
            rest.chars()
                .take_while(|ch| ch.is_ascii_digit())
                .collect::<String>()
                .parse::<u16>()
                .unwrap_or_else(|_| panic!("malformed --connect in args: {args}"))
        })
        .collect()
}

pub(crate) fn carrier_forward_port(args: &str) -> u16 {
    let marker = " -R 127.0.0.1:";
    let at = args
        .find(marker)
        .unwrap_or_else(|| panic!("missing -R in carrier args: {args}"));
    args[at + marker.len()..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .parse()
        .unwrap_or_else(|_| panic!("malformed -R port in carrier args: {args}"))
}

pub(crate) fn tunnel_local_port(args: &str) -> u16 {
    let marker = " -L 127.0.0.1:";
    let at = args
        .find(marker)
        .unwrap_or_else(|| panic!("missing -L in tunnel args: {args}"));
    args[at + marker.len()..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect::<String>()
        .parse()
        .unwrap_or_else(|_| panic!("malformed -L port in tunnel args: {args}"))
}

pub(crate) fn assert_logged_processes_exited(lines: &[(i32, String)]) {
    for (pid, args) in lines {
        let status = Command::new("kill")
            .arg("-0")
            .arg(pid.to_string())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .expect("run kill -0");
        assert!(
            !status.success(),
            "fake ssh pid {pid} still alive; args: {args}"
        );
    }
}

pub(crate) fn process_is_zombie(pid: i32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
        return false;
    };
    rest.trim_start().starts_with('Z')
}

pub(crate) fn wait_logged_processes_exited(lines: &[(i32, String)]) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let alive: Vec<_> = lines
            .iter()
            .filter(|(pid, _)| {
                if process_is_zombie(*pid) {
                    return false;
                }
                Command::new("kill")
                    .arg("-0")
                    .arg(pid.to_string())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .status()
                    .map(|status| status.success())
                    .unwrap_or(false)
            })
            .collect();
        if alive.is_empty() {
            return;
        }
        if Instant::now() >= deadline {
            panic!("fake ssh processes still alive after kill: {alive:?}");
        }
        thread::sleep(Duration::from_millis(20));
    }
}

pub(crate) fn free_dual_protocol_port() -> u16 {
    for _ in 0..100 {
        let udp = UdpSocket::bind(("0.0.0.0", 0)).unwrap();
        let port = udp.local_addr().unwrap().port();
        drop(udp);
        if let Ok(tcp) = TcpListener::bind(("0.0.0.0", port)) {
            drop(tcp);
            return port;
        }
    }
    panic!("could not find a free TCP/UDP port");
}

pub(crate) fn ping_control_socket(socket: &Path) -> bool {
    let Ok(mut stream) = UnixStream::connect(socket) else {
        return false;
    };
    if stream
        .set_read_timeout(Some(Duration::from_millis(500)))
        .is_err()
    {
        return false;
    }
    if stream.write_all(b"ping\n").is_err() || stream.flush().is_err() {
        return false;
    }
    let mut reply = [0u8; 16];
    let mut received = 0;
    loop {
        match stream.read(&mut reply[received..]) {
            Ok(0) => break,
            Ok(n) => {
                received += n;
                if reply[..received].ends_with(b"\n") || received == reply.len() {
                    break;
                }
            }
            Err(_) => return false,
        }
    }
    &reply[..received] == b"pong\n"
}

pub(crate) struct ForegroundServer {
    pub(crate) child: Child,
    pub(crate) socket: PathBuf,
    pub(crate) log: PathBuf,
}

impl ForegroundServer {
    pub(crate) fn start(dir: &Path, socket: &Path, extra: &[&str]) -> Self {
        Self::start_with_transport(dir, socket, "tcp", extra)
    }

    pub(crate) fn start_with_transport(
        dir: &Path,
        socket: &Path,
        transport: &str,
        extra: &[&str],
    ) -> Self {
        let log = dir.join("persistent-server.log");
        let log_file = fs::File::create(&log).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_qsync"));
        command.current_dir(dir).args([
            "server",
            "--control-socket",
            socket.to_str().unwrap(),
            "--transport",
            transport,
        ]);
        command.args(extra);
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log_file));
        let mut child = command.spawn().unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if ping_control_socket(socket) {
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                let log = fs::read_to_string(&log).unwrap_or_default();
                panic!("persistent server exited early with {status}: {log}");
            }
            if Instant::now() >= deadline {
                let _ = child.kill();
                let _ = child.wait();
                let log = fs::read_to_string(&log).unwrap_or_default();
                panic!("persistent server did not become ready: {log}");
            }
            thread::sleep(Duration::from_millis(20));
        }
        Self {
            child,
            socket: socket.to_path_buf(),
            log,
        }
    }

    pub(crate) fn stop(&mut self) -> std::process::Output {
        let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
            .args([
                "server",
                "--stop",
                "--control-socket",
                self.socket.to_str().unwrap(),
            ])
            .output()
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            if self.child.try_wait().unwrap().is_some() || Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(20));
        }
        output
    }

    pub(crate) fn assert_exited(&mut self) {
        let status = self
            .child
            .try_wait()
            .unwrap()
            .expect("persistent server did not exit");
        assert!(
            status.success(),
            "persistent server exited with {status}: {}",
            fs::read_to_string(&self.log).unwrap_or_default()
        );
    }

    pub(crate) fn kill(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ForegroundServer {
    fn drop(&mut self) {
        if self.child.try_wait().ok().flatten().is_none() {
            let _ = Command::new(env!("CARGO_BIN_EXE_qsync"))
                .args([
                    "server",
                    "--stop",
                    "--control-socket",
                    self.socket.to_str().unwrap(),
                ])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if self.child.try_wait().ok().flatten().is_some() {
                    return;
                }
                thread::sleep(Duration::from_millis(20));
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}
