#![cfg(unix)]

use std::collections::HashMap;
use std::fs;
use std::io::{BufReader, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, Shutdown, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qsync_core::checkpoint::{SourceIdentity, TransferMeta};
use qsync_core::checksum::{ChunkHasher, frame_checksum};
use qsync_core::chunk::ChunkPlan;
use qsync_core::protocol::control::{ControlMessage, PROTOCOL_VERSION, read_message};
use qsync_core::protocol::frame::MAX_FRAME_PAYLOAD;

fn temp_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!("qsync-e2e-test-{}-{nanos}", std::process::id()));
    fs::create_dir_all(&path).unwrap();
    path
}

fn write_pattern(path: &Path, size: usize) {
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

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn write_tunnel_forwarder(dir: &Path) -> PathBuf {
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

fn fake_ssh(dir: &Path) -> PathBuf {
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
struct FakeSocks5Options {
    auth: Option<(String, String)>,
    reject: bool,
}

struct FakeSocks5 {
    address: SocketAddr,
    targets: Arc<Mutex<Vec<(String, u16)>>>,
    stop: Arc<AtomicBool>,
    accept_thread: Option<JoinHandle<()>>,
}

impl FakeSocks5 {
    fn start() -> Self {
        Self::start_with(FakeSocks5Options {
            auth: None,
            reject: false,
        })
    }

    fn start_authenticated(username: &str, password: &str) -> Self {
        Self::start_with(FakeSocks5Options {
            auth: Some((username.to_string(), password.to_string())),
            reject: false,
        })
    }

    fn start_rejecting() -> Self {
        Self::start_with(FakeSocks5Options {
            auth: None,
            reject: true,
        })
    }

    fn start_with(options: FakeSocks5Options) -> Self {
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

    fn address(&self) -> String {
        self.address.to_string()
    }

    fn targets(&self) -> Vec<(String, u16)> {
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

fn handle_fake_socks5(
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

fn relay_fake_socks5(client: TcpStream, peer: TcpStream) {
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

fn strip_ansi(text: &str) -> String {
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

fn sidecar(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn chunk_hash(data: &[u8]) -> [u8; 32] {
    let mut hasher = ChunkHasher::new();
    for payload in data.chunks(MAX_FRAME_PAYLOAD) {
        hasher.update_frame(&frame_checksum(payload));
    }
    hasher.finalize()
}

fn write_partial_meta(source: &Path, dest: &Path, chunk_size: u32, committed: &[u64]) {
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

fn write_complete_meta(source: &Path, dest: &Path, chunk_size: u32) {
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

fn run_send(dir: &Path, source: &Path, dest: &Path, fake_ssh: &Path) -> std::process::Output {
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

fn send_command(
    dir: &Path,
    source: &Path,
    destination: &str,
    fake_ssh: &Path,
    extra_args: &[&str],
) -> Command {
    send_command_with_parallel(dir, source, destination, fake_ssh, 2, extra_args)
}

fn send_command_with_parallel(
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

fn receive_command(
    dir: &Path,
    source: &Path,
    destination: &Path,
    fake_ssh: &Path,
    extra_args: &[&str],
) -> Command {
    receive_command_with_parallel(dir, source, destination, fake_ssh, 2, extra_args)
}

fn receive_command_with_parallel(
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

fn reported_sent_elapsed(stderr: &str) -> f64 {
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

fn ssh_log_lines(path: &Path) -> Vec<(i32, String)> {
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

fn is_tunnel_invocation(args: &str) -> bool {
    args.contains(" -N ") && args.contains(" -L 127.0.0.1:")
}

fn is_reverse_carrier_invocation(args: &str) -> bool {
    args.contains(" -N ") && args.contains(" -R 127.0.0.1:")
}

fn is_primary_receive_invocation(args: &str) -> bool {
    args.contains(" sender --stdio --source ")
}

fn primary_receive_args(lines: &[(i32, String)]) -> &str {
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

fn connect_ports_from_args(args: &str) -> Vec<u16> {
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

fn carrier_forward_port(args: &str) -> u16 {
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

fn tunnel_local_port(args: &str) -> u16 {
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

fn assert_logged_processes_exited(lines: &[(i32, String)]) {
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

fn process_is_zombie(pid: i32) -> bool {
    let Ok(stat) = fs::read_to_string(format!("/proc/{pid}/stat")) else {
        return false;
    };
    let Some(rest) = stat.rsplit_once(')').map(|(_, rest)| rest) else {
        return false;
    };
    rest.trim_start().starts_with('Z')
}

fn wait_logged_processes_exited(lines: &[(i32, String)]) {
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

#[test]
fn real_binary_transfers_over_loopback_with_fake_ssh() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);

    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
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
        .unwrap();
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_with_tcp_socket_buffer() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 3 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--tcp-socket-buffer", "1MiB", "--verbose"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    assert!(
        stderr.contains("TCP socket buffer"),
        "expected TCP socket buffer log, stderr={stderr}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_with_direct_write_mode() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--write-mode", "direct", "--verbose"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    assert!(
        stderr.contains("effective_write_mode="),
        "expected write mode log, stderr={stderr}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_auto_transfers_over_loopback_with_fake_ssh() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "auto",
            "--verbose",
        ])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    if let Some(line) = stderr
        .lines()
        .find(|line| line.contains("auto selected data transport"))
    {
        // A loaded CI host can push even loopback RTT over the 10 ms
        // threshold, so only require a valid transport here. The threshold
        // itself is covered by the client unit test.
        assert!(
            line.contains("transport=Tcp") || line.contains("transport=Quic"),
            "auto selection log must name a transport: {line}"
        );
    }
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_over_quic_loopback_with_fake_ssh() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .env("RUST_LOG", "debug")
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "quic",
            "--blake3",
            "--verbose",
        ])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    let expected = qsync_core::summary::hash_file(&source).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().next().expect("missing blake3 line");
    assert_eq!(line, format!("{expected}  {}", source.display()));
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_over_multi_connection_quic_loopback_with_fake_ssh() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 9 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .env("RUST_LOG", "debug")
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "4",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "quic",
            "--quic-connections",
            "4",
            "--quic-udp-buffer",
            "32MiB",
            "--verbose",
        ])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_resumes_over_multi_connection_quic_from_existing_state() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .env("RUST_LOG", "debug")
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "4",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "quic",
            "--quic-connections",
            "4",
            "--verbose",
        ])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_binds_requested_port_range_for_multi_connection_quic() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let probe = std::net::UdpSocket::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let range_start = port.saturating_sub(5);
    let range_end = range_start.saturating_add(10);
    let range = format!("{range_start}-{range_end}");

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .env("RUST_LOG", "debug")
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "4",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "quic",
            "--quic-connections",
            "4",
            "--port-range",
            &range,
            "--verbose",
        ])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    let marker = "quic_ports=[";
    let marker_at = stderr
        .find(marker)
        .unwrap_or_else(|| panic!("no QUIC ports in stderr: {stderr}"));
    let rest = &stderr[marker_at + marker.len()..];
    let end = rest
        .find(']')
        .unwrap_or_else(|| panic!("unterminated QUIC ports in stderr: {stderr}"));
    let ports: Vec<u16> = rest[..end]
        .split(',')
        .map(|value| value.trim().parse().unwrap())
        .collect();
    assert_eq!(ports.len(), 4, "{stderr}");
    for port in ports {
        assert!(
            (range_start..=range_end).contains(&port),
            "QUIC port {port} is outside {range_start}-{range_end}"
        );
    }
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_resumes_over_quic_from_existing_state() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .env("RUST_LOG", "debug")
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "quic",
            "--verbose",
        ])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_over_quic_ipv6_loopback_with_fake_ssh() {
    if std::net::UdpSocket::bind("[::1]:0").is_err() {
        eprintln!("skipping: ::1 is unavailable");
        return;
    }

    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@[::1]:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "quic",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_over_ipv6_loopback_with_fake_ssh() {
    let probe = match TcpListener::bind("[::1]:0") {
        Ok(probe) => probe,
        Err(_) => {
            eprintln!("skipping: ::1 is unavailable");
            return;
        }
    };
    drop(probe);

    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@[::1]:{}", dest.display()),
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
        .unwrap();
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_reports_blake3_summary() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 9 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--blake3",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = qsync_core::summary::hash_file(&source).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().next().expect("missing blake3 line");
    assert_eq!(line, format!("{expected}  {}", source.display()));
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_binds_requested_port_range() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let range_start = port.saturating_sub(5);
    let range_end = range_start.saturating_add(10);
    let range = format!("{range_start}-{range_end}");

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .env("RUST_LOG", "debug")
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--port-range",
            &range,
            "--verbose",
        ])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    let marker = "sent ready port=";
    let marker_at = stderr
        .find(marker)
        .unwrap_or_else(|| panic!("no ready port in stderr: {stderr}"));
    let digits: String = stderr[marker_at + marker.len()..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    let bound = digits.parse::<u16>().unwrap();
    assert!(
        (range_start..=range_end).contains(&bound),
        "server port {bound} is outside {range_start}-{range_end}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_finishes_complete_part_left_before_rename() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_complete_meta(&source, &dest, 4 * 1024 * 1024);

    let output = run_send(&dir, &source, &dest, &fake_ssh);
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_finishes_complete_part_over_quic_without_data() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_complete_meta(&source, &dest, 4 * 1024 * 1024);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--protocol",
            "quic",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_reports_blake3_when_all_chunks_are_committed() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_complete_meta(&source, &dest, 4 * 1024 * 1024);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "send",
            source.to_str().unwrap(),
            &format!("fake@127.0.0.1:{}", dest.display()),
            "--ssh",
            fake_ssh.to_str().unwrap(),
            "--remote-bin",
            env!("CARGO_BIN_EXE_qsync"),
            "--parallel",
            "2",
            "--chunk-size",
            "4MiB",
            "--blake3",
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let expected = qsync_core::summary::hash_file(&source).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout.lines().next().expect("missing blake3 line");
    assert_eq!(line, format!("{expected}  {}", source.display()));
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_cleans_meta_after_rename_before_meta_removal() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let data = fs::read(&source).unwrap();
    fs::write(&dest, &data).unwrap();
    write_complete_meta(&source, &dest, 4 * 1024 * 1024);
    assert!(!sidecar(&dest, ".qsync.part").exists());

    let output = run_send(&dir, &source, &dest, &fake_ssh);
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_over_explicit_ssh_data_tunnel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh", "--blake3", "--verbose"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_TUNNEL_DELAY", "0.2")
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    let expected = qsync_core::summary::hash_file(&source).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().next(),
        Some(format!("{expected}  {}", source.display()).as_str())
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    assert!(stderr.contains("transport=Tcp"), "{stderr}");
    assert!(!stderr.contains("auto selected data transport"), "{stderr}");

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 3, "unexpected fake ssh log: {lines:?}");
    let control = lines
        .iter()
        .find(|(_, args)| !is_tunnel_invocation(args))
        .expect("missing control ssh invocation");
    let tunnels: Vec<_> = lines
        .iter()
        .filter(|(_, args)| is_tunnel_invocation(args))
        .collect();
    assert_eq!(tunnels.len(), 2, "expected two tunnels: {lines:?}");
    assert!(control.1.contains("--transport tcp"), "{}", control.1);
    for (_, args) in &tunnels {
        assert!(args.contains("-o ExitOnForwardFailure=yes"), "{args}");
        assert!(args.contains(" -- fake@127.0.0.1"), "{args}");
    }
    let local_ports: Vec<u16> = tunnels
        .iter()
        .map(|(_, args)| tunnel_local_port(args))
        .collect();
    assert_ne!(local_ports[0], local_ports[1], "{local_ports:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_resumes_over_ssh_data_tunnel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh", "--verbose"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert!(
        lines.iter().any(|(_, args)| is_tunnel_invocation(args)),
        "missing tunnel invocation: {lines:?}"
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn auto_data_path_falls_back_to_ssh_tunnel_when_direct_is_unreachable() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@data-unreachable.invalid:{}", dest.display()),
        &fake_ssh,
        &["--protocol", "tcp", "--connect-timeout", "1s", "--verbose"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("falling back to SSH data tunnel"),
        "{stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 3, "unexpected fake ssh log: {lines:?}");
    assert_eq!(
        lines
            .iter()
            .filter(|(_, args)| is_tunnel_invocation(args))
            .count(),
        2
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn direct_data_path_fails_without_ssh_tunnel_fallback() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@data-unreachable.invalid:{}", dest.display()),
        &fake_ssh,
        &[
            "--data-path",
            "direct",
            "--protocol",
            "tcp",
            "--connect-timeout",
            "1s",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(4), "stderr={stderr}");
    assert!(stderr.contains("resolve"), "{stderr}");
    assert!(!dest.exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 1, "unexpected fake ssh log: {lines:?}");
    assert!(!lines.iter().any(|(_, args)| is_tunnel_invocation(args)));
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn auto_data_path_keeps_direct_connection_without_starting_tunnel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--protocol", "tcp", "--verbose"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !stderr.contains("falling back to SSH data tunnel"),
        "{stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 1, "unexpected fake ssh log: {lines:?}");
    assert!(!lines.iter().any(|(_, args)| is_tunnel_invocation(args)));
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ssh_data_path_rejects_quic_protocol() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 1024 * 1024);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--protocol", "quic", "--data-path", "ssh"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr={stderr}");
    assert!(stderr.contains("--data-path ssh"), "{stderr}");
    assert!(!log.exists());
    assert!(!dest.exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ssh_data_path_reports_tunnel_exit_and_cleans_up() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh", "--connect-timeout", "1s"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_TUNNEL_EXIT", "255")
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(4), "stderr={stderr}");
    assert!(stderr.contains("SSH data tunnel exited"), "{stderr}");
    assert!(stderr.contains("AllowTcpForwarding"), "{stderr}");
    assert!(!dest.exists());

    let lines = ssh_log_lines(&log);
    let tunnel_count = lines
        .iter()
        .filter(|(_, args)| is_tunnel_invocation(args))
        .count();
    assert_eq!(tunnel_count, 3, "unexpected tunnel attempts: {lines:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn ssh_data_path_reports_denied_forwarding() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh", "--connect-timeout", "2s"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_DENY_FORWARD", "1")
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(4), "stderr={stderr}");
    assert!(stderr.contains("SSH data tunnel"), "{stderr}");
    assert!(stderr.contains("AllowTcpForwarding"), "{stderr}");
    assert!(!dest.exists());

    let lines = ssh_log_lines(&log);
    assert!(
        lines.iter().any(|(_, args)| is_tunnel_invocation(args)),
        "missing tunnel invocation: {lines:?}"
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_ssh_carriers_one_keeps_single_tunnel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh", "--ssh-carriers", "1"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 2, "unexpected fake ssh log: {lines:?}");
    let tunnels = lines
        .iter()
        .filter(|(_, args)| is_tunnel_invocation(args))
        .collect::<Vec<_>>();
    assert_eq!(tunnels.len(), 1, "{lines:?}");
    assert!(tunnels[0].1.contains(" -N "), "{}", tunnels[0].1);
    assert!(
        tunnels[0].1.contains("-o ExitOnForwardFailure=yes"),
        "{}",
        tunnels[0].1
    );
    assert!(
        tunnels[0].1.contains(" -- fake@127.0.0.1"),
        "{}",
        tunnels[0].1
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_ssh_carriers_auto_caps_at_three_and_round_robins_streams() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");
    let accept_log = dir.join("accepts.log");

    let output = send_command_with_parallel(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        5,
        &["--data-path", "ssh"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_ACCEPT_LOG", &accept_log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 4, "unexpected fake ssh log: {lines:?}");
    let tunnels = lines
        .iter()
        .filter(|(_, args)| is_tunnel_invocation(args))
        .collect::<Vec<_>>();
    assert_eq!(tunnels.len(), 3, "expected three tunnels: {lines:?}");
    for (_, args) in &tunnels {
        assert!(args.contains(" -N "), "{args}");
        assert!(args.contains("Compression=no"), "{args}");
        assert!(args.contains("ExitOnForwardFailure=yes"), "{args}");
    }
    let local_ports: Vec<u16> = tunnels
        .iter()
        .map(|(_, args)| tunnel_local_port(args))
        .collect();
    let mut unique_ports = local_ports.clone();
    unique_ports.sort_unstable();
    unique_ports.dedup();
    assert_eq!(unique_ports.len(), 3, "{local_ports:?}");

    let mut accepts = HashMap::<u16, usize>::new();
    for line in fs::read_to_string(&accept_log).unwrap().lines() {
        *accepts.entry(line.parse::<u16>().unwrap()).or_default() += 1;
    }
    let mut counts: Vec<usize> = local_ports
        .iter()
        .map(|port| accepts.get(port).copied().unwrap_or(0))
        .collect();
    counts.sort_unstable();
    assert_eq!(counts, vec![1, 2, 2], "{accepts:?} {local_ports:?}");
    assert_eq!(accepts.values().sum::<usize>(), 5, "{accepts:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_extra_tunnel_failure_degrades_to_primary() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");
    let accept_log = dir.join("accepts.log");
    let fail_file = dir.join("forward-fail-count");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_ACCEPT_LOG", &accept_log)
    .env("QSYNC_FAKE_SSH_FORWARD_FAIL_FILE", &fail_file)
    .env("QSYNC_FAKE_SSH_FORWARD_FAIL_FROM", "2")
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("continuing with established tunnels"),
        "expected degradation warning, stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 5, "unexpected fake ssh log: {lines:?}");
    assert_eq!(
        lines
            .iter()
            .filter(|(_, args)| is_tunnel_invocation(args))
            .count(),
        4,
        "expected primary plus three extra attempts: {lines:?}"
    );
    let mut accepts = HashMap::<u16, usize>::new();
    for line in fs::read_to_string(&accept_log).unwrap().lines() {
        *accepts.entry(line.parse::<u16>().unwrap()).or_default() += 1;
    }
    assert_eq!(accepts.len(), 1, "{accepts:?}");
    assert_eq!(accepts.values().next().copied(), Some(2), "{accepts:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_primary_tunnel_retries_local_port_conflict() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");
    let accept_log = dir.join("accepts.log");
    let fail_file = dir.join("forward-fail-count");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_ACCEPT_LOG", &accept_log)
    .env("QSYNC_FAKE_SSH_FORWARD_FAIL_FILE", &fail_file)
    .env("QSYNC_FAKE_SSH_FORWARD_FAIL_AT", "1")
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("retrying with a new local port"),
        "expected local port retry warning, stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 4, "unexpected fake ssh log: {lines:?}");
    let local_ports: Vec<u16> = lines
        .iter()
        .filter(|(_, args)| is_tunnel_invocation(args))
        .map(|(_, args)| tunnel_local_port(args))
        .collect();
    assert_eq!(local_ports.len(), 3, "{lines:?}");
    let mut unique_ports = local_ports.clone();
    unique_ports.sort_unstable();
    unique_ports.dedup();
    assert_eq!(unique_ports.len(), 3, "{local_ports:?}");

    let mut accepts = HashMap::<u16, usize>::new();
    for line in fs::read_to_string(&accept_log).unwrap().lines() {
        *accepts.entry(line.parse::<u16>().unwrap()).or_default() += 1;
    }
    assert_eq!(accepts.len(), 2, "{accepts:?}");
    assert!(accepts.values().all(|count| *count == 1), "{accepts:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_extra_tunnel_retries_local_port_conflict() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");
    let accept_log = dir.join("accepts.log");
    let fail_file = dir.join("forward-fail-count");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_ACCEPT_LOG", &accept_log)
    .env("QSYNC_FAKE_SSH_FORWARD_FAIL_FILE", &fail_file)
    .env("QSYNC_FAKE_SSH_FORWARD_FAIL_AT", "2")
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("retrying with a new local port"),
        "expected local port retry warning, stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 4, "unexpected fake ssh log: {lines:?}");
    let local_ports: Vec<u16> = lines
        .iter()
        .filter(|(_, args)| is_tunnel_invocation(args))
        .map(|(_, args)| tunnel_local_port(args))
        .collect();
    assert_eq!(local_ports.len(), 3, "{lines:?}");
    let mut unique_ports = local_ports.clone();
    unique_ports.sort_unstable();
    unique_ports.dedup();
    assert_eq!(unique_ports.len(), 3, "{local_ports:?}");

    let mut accepts = HashMap::<u16, usize>::new();
    for line in fs::read_to_string(&accept_log).unwrap().lines() {
        *accepts.entry(line.parse::<u16>().unwrap()).or_default() += 1;
    }
    assert_eq!(accepts.len(), 2, "{accepts:?}");
    assert!(accepts.values().all(|count| *count == 1), "{accepts:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_explicit_ssh_carriers_rejects_more_than_parallel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh", "--ssh-carriers", "3"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert_eq!(output.status.code(), Some(2), "stderr={stderr}");
    assert!(
        stderr.contains("--ssh-carriers 3 requires --parallel >= 3"),
        "stderr={stderr}"
    );
    assert!(!dest.exists());
    assert!(
        !log.exists(),
        "SSH unexpectedly spawned: {:?}",
        ssh_log_lines(&log)
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_multi_tunnel_resumes_from_existing_state() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command_with_parallel(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        3,
        &["--data-path", "ssh", "--ssh-carriers", "3"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("resumed"), "stderr={stderr}");
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 4, "unexpected fake ssh log: {lines:?}");
    assert_eq!(
        lines
            .iter()
            .filter(|(_, args)| is_tunnel_invocation(args))
            .count(),
        3,
        "{lines:?}"
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn send_multi_tunnel_resumes_after_kill() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 16 * 1024 * 1024);
    let data = fs::read(&source).unwrap();
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let mut command = send_command_with_parallel(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        3,
        &[
            "--data-path",
            "ssh",
            "--bw-limit",
            "8m",
            "--ssh-carriers",
            "3",
        ],
    );
    command
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();

    let meta_path = sidecar(&dest, ".qsync.meta");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(bytes) = fs::read(&meta_path) {
            if let Ok(decoded) = TransferMeta::decode_file(&bytes) {
                if decoded.meta.completed_chunks() >= 1 {
                    break;
                }
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            panic!("send exited before the first checkpoint: {status}");
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for the first send checkpoint");
        }
        thread::sleep(Duration::from_millis(10));
    }

    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        !output.status.success(),
        "killed send unexpectedly succeeded"
    );
    assert!(sidecar(&dest, ".qsync.part").exists());
    assert!(!dest.exists());

    let killed_lines = ssh_log_lines(&log);
    assert_eq!(
        killed_lines.len(),
        4,
        "unexpected fake ssh log: {killed_lines:?}"
    );
    wait_logged_processes_exited(&killed_lines);

    let second_log = dir.join("fake-ssh-second.log");
    let output = send_command_with_parallel(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        3,
        &["--data-path", "ssh", "--ssh-carriers", "3"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &second_log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "resume failed: status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("resumed"), "stderr={stderr}");
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let second_lines = ssh_log_lines(&second_log);
    assert_eq!(
        second_lines.len(),
        4,
        "unexpected fake ssh log: {second_lines:?}"
    );
    assert_logged_processes_exited(&second_lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_over_socks5_data_path() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let proxy = FakeSocks5::start();
    let proxy_address = proxy.address();
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &[
            "--data-path",
            "socks5",
            "--socks5",
            &proxy_address,
            "--blake3",
            "--verbose",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    let expected = qsync_core::summary::hash_file(&source).unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert_eq!(
        stdout.lines().next(),
        Some(format!("{expected}  {}", source.display()).as_str())
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    assert!(stderr.contains("transport=Tcp"), "{stderr}");
    assert!(!stderr.contains("auto selected data transport"), "{stderr}");

    let targets = proxy.targets();
    assert_eq!(targets.len(), 2, "unexpected SOCKS5 targets: {targets:?}");
    let data_port = targets[0].1;
    assert_ne!(data_port, 0);
    assert!(
        targets
            .iter()
            .all(|(host, port)| host == "127.0.0.1" && *port == data_port),
        "unexpected SOCKS5 targets: {targets:?}"
    );

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 1, "unexpected fake ssh log: {lines:?}");
    assert!(!lines.iter().any(|(_, args)| is_tunnel_invocation(args)));
    assert_logged_processes_exited(&lines);
    drop(proxy);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_resumes_over_socks5_data_path() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let proxy = FakeSocks5::start();
    let proxy_address = proxy.address();
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &[
            "--data-path",
            "socks5",
            "--socks5",
            &proxy_address,
            "--verbose",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let targets = proxy.targets();
    assert_eq!(targets.len(), 2, "unexpected SOCKS5 targets: {targets:?}");
    let lines = ssh_log_lines(&log);
    assert!(!lines.iter().any(|(_, args)| is_tunnel_invocation(args)));
    assert_logged_processes_exited(&lines);
    drop(proxy);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_transfers_over_authenticated_socks5_proxy() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let proxy = FakeSocks5::start_authenticated("alice", "secret");
    let proxy_address = proxy.address();
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &[
            "--data-path",
            "socks5",
            "--socks5",
            &proxy_address,
            "--socks5-user",
            "alice",
            "--socks5-password",
            "secret",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    assert_eq!(proxy.targets().len(), 2);
    let lines = ssh_log_lines(&log);
    assert_logged_processes_exited(&lines);
    drop(proxy);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn socks5_data_path_rejects_quic_and_missing_proxy() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 1024 * 1024);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &[
            "--protocol",
            "quic",
            "--data-path",
            "socks5",
            "--socks5",
            "127.0.0.1:1080",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr={stderr}");
    assert!(stderr.contains("--data-path socks5"), "{stderr}");
    assert!(!log.exists());
    assert!(!dest.exists());

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "socks5"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(2), "stderr={stderr}");
    assert!(stderr.contains("--socks5"), "{stderr}");
    assert!(!log.exists());
    assert!(!dest.exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn socks5_data_path_reports_proxy_failure() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let proxy = FakeSocks5::start_rejecting();
    let proxy_address = proxy.address();
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &[
            "--data-path",
            "socks5",
            "--socks5",
            &proxy_address,
            "--connect-timeout",
            "2s",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert_eq!(output.status.code(), Some(4), "stderr={stderr}");
    assert!(stderr.contains("SOCKS5 proxy"), "{stderr}");
    assert!(
        stderr.contains("connection not allowed by ruleset"),
        "{stderr}"
    );
    assert!(stderr.contains("reply 0x02"), "{stderr}");
    assert!(!dest.exists());
    assert_eq!(proxy.targets().len(), 1);

    let lines = ssh_log_lines(&log);
    assert!(!lines.iter().any(|(_, args)| is_tunnel_invocation(args)));
    assert_logged_processes_exited(&lines);
    drop(proxy);

    fs::remove_dir_all(&dir).unwrap();
}

fn free_dual_protocol_port() -> u16 {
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

fn ping_control_socket(socket: &Path) -> bool {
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

struct ForegroundServer {
    child: Child,
    socket: PathBuf,
    log: PathBuf,
}

impl ForegroundServer {
    fn start(dir: &Path, socket: &Path, extra: &[&str]) -> Self {
        Self::start_with_transport(dir, socket, "tcp", extra)
    }

    fn start_with_transport(dir: &Path, socket: &Path, transport: &str, extra: &[&str]) -> Self {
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

    fn stop(&mut self) -> std::process::Output {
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

    fn assert_exited(&mut self) {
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

    fn kill(&mut self) {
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

#[test]
fn persistent_server_serves_sequential_transfers_and_resumes() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let fake_ssh = fake_ssh(&dir);

    // A single port forces the second session to rebind the same port
    // immediately after the first one closes.
    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let range = format!("{port}-{port}");
    let mut server = ForegroundServer::start(
        &dir,
        &socket,
        &["--port-range", &range, "--tcp-socket-buffer", "1MiB"],
    );
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let socket_arg = socket.to_str().unwrap();

    let source_one = dir.join("source-one.bin");
    let dest_one = dir.join("dest-one.bin");
    write_pattern(&source_one, 5 * 1024 * 1024 + 1234);
    let output = send_command(
        &dir,
        &source_one,
        &format!("fake@127.0.0.1:{}", dest_one.display()),
        &fake_ssh,
        &["--server-socket", socket_arg, "--tcp-socket-buffer", "1MiB"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source_one).unwrap(), fs::read(&dest_one).unwrap());
    assert!(!sidecar(&dest_one, ".qsync.part").exists());
    assert!(!sidecar(&dest_one, ".qsync.meta").exists());
    assert!(server.child.try_wait().unwrap().is_none());
    assert!(socket.exists());

    let source_two = dir.join("source-two.bin");
    let dest_two = dir.join("dest-two.bin");
    let chunk_size = 4 * 1024 * 1024;
    write_pattern(&source_two, 9 * 1024 * 1024 + 1234);
    let data = fs::read(&source_two).unwrap();
    fs::write(sidecar(&dest_two, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source_two, &dest_two, chunk_size as u32, &[0, 1]);
    let output = send_command(
        &dir,
        &source_two,
        &format!("fake@127.0.0.1:{}", dest_two.display()),
        &fake_ssh,
        &["--server-socket", socket_arg, "--tcp-socket-buffer", "1MiB"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&dest_two).unwrap(), data);
    assert!(!sidecar(&dest_two, ".qsync.part").exists());
    assert!(!sidecar(&dest_two, ".qsync.meta").exists());
    assert!(server.child.try_wait().unwrap().is_none());

    let output = server.stop();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    assert!(String::from_utf8_lossy(&output.stdout).contains("stopped"));
    server.assert_exited();
    assert!(!socket.exists());
}

#[test]
fn persistent_server_resumes_after_kill_with_v2_journal_meta() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let fake_ssh = fake_ssh(&dir);

    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 16 * 1024 * 1024);
    let data = fs::read(&source).unwrap();

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let range = format!("{port}-{port}");
    let mut server = ForegroundServer::start(
        &dir,
        &socket,
        &[
            "--port-range",
            &range,
            "--checkpoint-bytes",
            "4MiB",
            "--checkpoint-interval",
            "50ms",
        ],
    );
    let socket_arg = socket.to_str().unwrap();

    let mut command = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--server-socket", socket_arg, "--bw-limit", "8m"],
    );
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut client = command.spawn().unwrap();

    let meta_path = sidecar(&dest, ".qsync.meta");
    let deadline = Instant::now() + Duration::from_secs(30);
    let decoded = loop {
        if let Ok(bytes) = fs::read(&meta_path) {
            if let Ok(decoded) = TransferMeta::decode_file(&bytes) {
                if decoded.meta.completed_chunks() >= 1 {
                    break decoded;
                }
            }
        }
        if let Ok(Some(status)) = client.try_wait() {
            panic!("sender exited before the first checkpoint: {status}");
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for the first journal checkpoint");
        }
        thread::sleep(Duration::from_millis(10));
    };
    assert_eq!(decoded.version, 2);
    assert!(decoded.journal_len >= 104, "{decoded:?}");
    assert!(!decoded.meta.is_complete());

    server.kill();
    let output = client.wait_with_output().unwrap();
    assert!(
        !output.status.success(),
        "sender should fail when the receiver is killed: stdout={}\nstderr={}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );

    let persisted = TransferMeta::decode_file(&fs::read(&meta_path).unwrap()).unwrap();
    assert_eq!(persisted.version, 2);
    assert!(persisted.journal_len >= 104, "{persisted:?}");
    assert!(persisted.meta.completed_chunks() >= 1);
    assert!(!persisted.meta.is_complete());
    assert!(sidecar(&dest, ".qsync.part").exists());
    assert!(!dest.exists());
    drop(server);
    fs::remove_file(&socket).ok();

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let range = format!("{port}-{port}");
    let mut server = ForegroundServer::start(
        &dir,
        &socket,
        &[
            "--port-range",
            &range,
            "--checkpoint-bytes",
            "4MiB",
            "--checkpoint-interval",
            "50ms",
        ],
    );
    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--server-socket", socket_arg],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "resume failed: status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let output = server.stop();
    let stop_stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stop_stderr}");
    server.assert_exited();
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn persistent_server_rejects_busy_attach_and_stop_cancels_active_session() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let mut server = ForegroundServer::start(&dir, &socket, &[]);

    let mut first = UnixStream::connect(&socket).unwrap();
    first.write_all(b"attach\n").unwrap();
    first.flush().unwrap();
    let mut first_reader = BufReader::new(first.try_clone().unwrap());
    let ready = read_message(&mut first_reader)
        .unwrap()
        .expect("ready message");
    match ready {
        ControlMessage::Ready {
            protocol,
            tcp_port,
            quic,
            ..
        } => {
            assert_eq!(protocol, PROTOCOL_VERSION);
            assert!(tcp_port.is_some());
            assert!(quic.is_none());
        }
        other => panic!("expected ready, got {other:?}"),
    }

    let mut second = UnixStream::connect(&socket).unwrap();
    second.write_all(b"attach\n").unwrap();
    second.flush().unwrap();
    let mut second_reader = BufReader::new(second);
    let busy = read_message(&mut second_reader)
        .unwrap()
        .expect("busy error message");
    match busy {
        ControlMessage::Error { code, message } => {
            assert_eq!(code, 4);
            assert!(message.contains("busy"), "{message}");
        }
        other => panic!("expected busy error, got {other:?}"),
    }

    let output = server.stop();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    server.assert_exited();
    assert!(!socket.exists());

    let mut buffer = [0u8; 64];
    assert_eq!(first_reader.read(&mut buffer).unwrap_or(0), 0);
}

#[test]
fn persistent_server_write_mode_is_fixed_at_startup() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let fake_ssh = fake_ssh(&dir);
    let mut server = ForegroundServer::start(&dir, &socket, &["--write-mode", "direct"]);
    let socket_arg = socket.to_str().unwrap();

    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);

    let rejected = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--server-socket", socket_arg, "--write-mode", "direct"],
    )
    .output()
    .unwrap();
    let rejected_stderr = String::from_utf8_lossy(&rejected.stderr);
    assert!(!rejected.status.success(), "status={:?}", rejected.status);
    assert!(
        rejected_stderr.contains("--write-mode") && rejected_stderr.contains("--server-socket"),
        "stderr={rejected_stderr}"
    );
    assert!(!dest.exists());

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--server-socket", socket_arg],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let log = strip_ansi(&fs::read_to_string(&server.log).unwrap_or_default());
    assert!(
        log.contains("requested_write_mode=direct"),
        "expected forwarded write mode in server log: {log}"
    );

    let output = server.stop();
    let stop_stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stop_stderr}");
    server.assert_exited();
    assert!(!socket.exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn persistent_server_start_detaches_and_cleans_stale_socket() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let fake_ssh = fake_ssh(&dir);

    let stale = UnixListener::bind(&socket).unwrap();
    drop(stale);
    assert!(socket.exists());

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "server",
            "--start",
            "--control-socket",
            socket.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "status={:?}\nstderr={stderr}",
        output.status
    );
    let pid = stdout
        .split_whitespace()
        .find_map(|part| part.strip_prefix("pid="))
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or_else(|| panic!("no pid in stdout: {stdout}"));
    assert!(stdout.contains(&format!("socket={}", socket.display())));

    struct DetachedGuard {
        pid: i32,
        socket: PathBuf,
    }
    impl Drop for DetachedGuard {
        fn drop(&mut self) {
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
            let _ = Command::new("kill")
                .args(["-9", &self.pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let guard = DetachedGuard {
        pid,
        socket: socket.clone(),
    };

    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--server-socket", socket.to_str().unwrap()],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .args([
            "server",
            "--stop",
            "--control-socket",
            socket.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    assert!(!socket.exists());
    std::mem::forget(guard);
}

#[test]
fn server_socket_send_reports_missing_control_socket() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 1024 * 1024);
    let fake_ssh = fake_ssh(&dir);
    let missing = dir.join("missing.sock");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--server-socket", missing.to_str().unwrap()],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "stderr={stderr}");
    assert!(stderr.contains("control socket"), "{stderr}");
    assert!(!dest.exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn persistent_quic_server_serves_sequential_transfers_and_reuses_port() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let fake_ssh = fake_ssh(&dir);
    let port = free_dual_protocol_port();
    let range = format!("{port}-{port}");
    let mut server =
        ForegroundServer::start_with_transport(&dir, &socket, "quic", &["--port-range", &range]);
    assert_eq!(
        fs::metadata(&socket).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let socket_arg = socket.to_str().unwrap();

    let source_one = dir.join("source-one.bin");
    let dest_one = dir.join("dest-one.bin");
    write_pattern(&source_one, 5 * 1024 * 1024 + 1234);
    let output = send_command(
        &dir,
        &source_one,
        &format!("fake@127.0.0.1:{}", dest_one.display()),
        &fake_ssh,
        &["--server-socket", socket_arg, "--protocol", "quic"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source_one).unwrap(), fs::read(&dest_one).unwrap());
    assert!(!sidecar(&dest_one, ".qsync.part").exists());
    assert!(!sidecar(&dest_one, ".qsync.meta").exists());
    assert!(server.child.try_wait().unwrap().is_none());

    let source_two = dir.join("source-two.bin");
    let dest_two = dir.join("dest-two.bin");
    let chunk_size = 4 * 1024 * 1024;
    write_pattern(&source_two, 9 * 1024 * 1024 + 1234);
    let data = fs::read(&source_two).unwrap();
    fs::write(sidecar(&dest_two, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source_two, &dest_two, chunk_size as u32, &[0, 1]);
    let output = send_command(
        &dir,
        &source_two,
        &format!("fake@127.0.0.1:{}", dest_two.display()),
        &fake_ssh,
        &["--server-socket", socket_arg, "--protocol", "quic"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&dest_two).unwrap(), data);
    assert!(!sidecar(&dest_two, ".qsync.part").exists());
    assert!(!sidecar(&dest_two, ".qsync.meta").exists());
    assert!(server.child.try_wait().unwrap().is_none());

    // Stop while a QUIC session is waiting for file_info; the worker must
    // close its endpoint and exit before --stop replies.
    let mut active = UnixStream::connect(&socket).unwrap();
    active.write_all(b"attach\n").unwrap();
    active.flush().unwrap();
    let mut reader = BufReader::new(active.try_clone().unwrap());
    let ready = read_message(&mut reader).unwrap().expect("ready message");
    match ready {
        ControlMessage::Ready { tcp_port, quic, .. } => {
            assert!(tcp_port.is_none());
            let info = quic.expect("quic info");
            assert_eq!(info.connections, 1);
            assert_eq!(info.ports, vec![port]);
        }
        other => panic!("expected ready, got {other:?}"),
    }
    let output = server.stop();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    server.assert_exited();
    assert!(!socket.exists());
    let mut buffer = [0u8; 64];
    assert_eq!(reader.read(&mut buffer).unwrap_or(0), 0);
    drop(active);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn persistent_both_server_switches_transports_and_releases_quic() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let fake_ssh = fake_ssh(&dir);
    let port = free_dual_protocol_port();
    let range = format!("{port}-{port}");
    let mut server =
        ForegroundServer::start_with_transport(&dir, &socket, "both", &["--port-range", &range]);
    let socket_arg = socket.to_str().unwrap();

    for (index, protocol) in ["tcp", "quic", "auto"].into_iter().enumerate() {
        let source = dir.join(format!("source-{index}.bin"));
        let dest = dir.join(format!("dest-{index}.bin"));
        write_pattern(&source, 3 * 1024 * 1024 + index + 100);
        let output = send_command(
            &dir,
            &source,
            &format!("fake@127.0.0.1:{}", dest.display()),
            &fake_ssh,
            &["--server-socket", socket_arg, "--protocol", protocol],
        )
        .output()
        .unwrap();
        let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success(),
            "protocol={protocol} status={:?}\nstdout={}\nstderr={stderr}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
        assert!(!sidecar(&dest, ".qsync.part").exists());
        assert!(!sidecar(&dest, ".qsync.meta").exists());
        assert!(server.child.try_wait().unwrap().is_none());
    }

    let output = server.stop();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    server.assert_exited();
    assert!(!socket.exists());
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn persistent_quic_start_forwards_quic_options() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .current_dir(&dir)
        .args([
            "server",
            "--start",
            "--control-socket",
            socket.to_str().unwrap(),
            "--transport",
            "quic",
            "--quic-connections",
            "2",
            "--quic-udp-buffer",
            "32MiB",
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "status={:?}\nstderr={stderr}\nstdout={stdout}",
        output.status
    );
    let pid = stdout
        .split_whitespace()
        .find_map(|part| part.strip_prefix("pid="))
        .and_then(|value| value.parse::<i32>().ok())
        .unwrap_or_else(|| panic!("no pid in stdout: {stdout}"));

    struct DetachedGuard {
        pid: i32,
        socket: PathBuf,
    }
    impl Drop for DetachedGuard {
        fn drop(&mut self) {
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
            let _ = Command::new("kill")
                .args(["-9", &self.pid.to_string()])
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
    let guard = DetachedGuard {
        pid,
        socket: socket.clone(),
    };

    let fake_ssh = fake_ssh(&dir);
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &[
            "--server-socket",
            socket.to_str().unwrap(),
            "--protocol",
            "quic",
        ],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let mut active = UnixStream::connect(&socket).unwrap();
    active.write_all(b"attach\n").unwrap();
    active.flush().unwrap();
    let mut reader = BufReader::new(active);
    let ready = read_message(&mut reader).unwrap().expect("ready message");
    match ready {
        ControlMessage::Ready { tcp_port, quic, .. } => {
            assert!(tcp_port.is_none());
            let info = quic.expect("quic info");
            assert_eq!(info.connections, 2);
            assert_eq!(info.ports.len(), 2);
        }
        other => panic!("expected ready, got {other:?}"),
    }
    drop(reader);

    let output = Command::new(env!("CARGO_BIN_EXE_qsync"))
        .args([
            "server",
            "--stop",
            "--control-socket",
            socket.to_str().unwrap(),
        ])
        .output()
        .unwrap();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    assert!(!socket.exists());
    std::mem::forget(guard);
    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_receives_over_loopback_with_fake_ssh() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &[])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.stdout.is_empty(),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    assert!(!dir.join("qsync-receive").exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 2, "unexpected fake ssh log: {lines:?}");
    assert_eq!(
        lines
            .iter()
            .filter(|(_, args)| is_reverse_carrier_invocation(args))
            .count(),
        1,
        "expected one extra reverse carrier: {lines:?}"
    );
    let args = primary_receive_args(&lines);
    assert!(args.contains(" -R 127.0.0.1:"), "{args}");
    assert_eq!(connect_ports_from_args(args).len(), 2, "{args}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_resumes_with_receive_over_fake_ssh() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &[])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("resumed"), "stderr={stderr}");
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_rejects_existing_destination_and_honors_local_overwrite() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    fs::write(&dest, b"existing destination").unwrap();
    let fake_ssh = fake_ssh(&dir);

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &[])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        !output.status.success(),
        "receive unexpectedly succeeded: {stderr}"
    );
    assert_eq!(fs::read(&dest).unwrap(), b"existing destination");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &["--overwrite"])
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_reports_reverse_forwarding_failure() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &["--ssh-carriers", "1"])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .env("QSYNC_FAKE_SSH_DENY_REMOTE_FORWARD", "1")
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "stderr={stderr}");
    assert!(
        stderr.contains("AllowTcpForwarding"),
        "expected forwarding hint, stderr={stderr}"
    );
    assert!(
        stderr.contains("remote port forwarding failed"),
        "expected ssh forwarding error, stderr={stderr}"
    );
    assert!(!dest.exists());
    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 3, "expected three attempts: {lines:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_retries_remote_forward_port_conflict() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");
    let fail_file = dir.join("reverse-fail-count");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &["--ssh-carriers", "1"])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .env("QSYNC_FAKE_SSH_REVERSE_FAIL_FILE", &fail_file)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("retrying with a new remote port"),
        "stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 2, "expected one retry: {lines:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_reports_remote_sender_failure_without_retry() {
    let dir = temp_dir();
    let missing = dir.join("missing.bin");
    let dest = dir.join("dest.bin");
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(&dir, &missing, &dest, &fake_ssh, &[])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "stderr={stderr}");
    assert!(stderr.contains("stat source"), "stderr={stderr}");
    assert!(!dest.exists());
    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 2, "unexpected retry: {lines:?}");
    assert_eq!(
        lines
            .iter()
            .filter(|(_, args)| is_primary_receive_invocation(args))
            .count(),
        1,
        "unexpected primary retry: {lines:?}"
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_enforces_bw_limit_on_tcp_and_quic() {
    for protocol in ["tcp", "quic"] {
        let dir = temp_dir();
        let source = dir.join("source.bin");
        let dest = dir.join("dest.bin");
        write_pattern(&source, 8 * 1024 * 1024);
        let fake_ssh = fake_ssh(&dir);

        let output = send_command(
            &dir,
            &source,
            &format!("fake@127.0.0.1:{}", dest.display()),
            &fake_ssh,
            &["--protocol", protocol, "--bw-limit", "8m"],
        )
        .output()
        .unwrap();
        let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
        assert!(
            output.status.success(),
            "protocol={protocol} status={:?}\nstdout={}\nstderr={stderr}",
            output.status,
            String::from_utf8_lossy(&output.stdout)
        );
        assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
        assert!(!sidecar(&dest, ".qsync.part").exists());
        assert!(!sidecar(&dest, ".qsync.meta").exists());
        let elapsed = reported_sent_elapsed(&stderr);
        assert!(
            (0.8..=2.5).contains(&elapsed),
            "protocol={protocol} unexpected transfer elapsed {elapsed}s\nstderr={stderr}"
        );

        fs::remove_dir_all(&dir).unwrap();
    }
}

#[test]
fn real_binary_enforces_bw_limit_over_ssh_data_tunnel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 4 * 1024 * 1024);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--data-path", "ssh", "--bw-limit", "8m"],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let elapsed = reported_sent_elapsed(&stderr);
    assert!(
        (0.4..=2.0).contains(&elapsed),
        "unexpected transfer elapsed {elapsed}s\nstderr={stderr}"
    );
    let lines = ssh_log_lines(&log);
    assert!(
        lines.iter().any(|(_, args)| is_tunnel_invocation(args)),
        "missing tunnel invocation: {lines:?}"
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_enforces_bw_limit_over_socks5_data_path() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 4 * 1024 * 1024);
    let proxy = FakeSocks5::start();
    let proxy_address = proxy.address();
    let fake_ssh = fake_ssh(&dir);

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &[
            "--data-path",
            "socks5",
            "--socks5",
            &proxy_address,
            "--bw-limit",
            "8m",
        ],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let elapsed = reported_sent_elapsed(&stderr);
    assert!(
        (0.4..=2.0).contains(&elapsed),
        "unexpected transfer elapsed {elapsed}s\nstderr={stderr}"
    );
    drop(proxy);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_forwards_bw_limit_to_remote_sender() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 4 * 1024 * 1024);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &["--bw-limit", "8m"])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.stdout.is_empty(),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let elapsed = reported_sent_elapsed(&stderr);
    assert!(
        (0.4..=2.0).contains(&elapsed),
        "unexpected transfer elapsed {elapsed}s\nstderr={stderr}"
    );
    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 2, "unexpected fake ssh log: {lines:?}");
    let args = primary_receive_args(&lines);
    assert!(
        args.contains("--bw-limit '8388608B'"),
        "missing forwarded bw limit: {args}"
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn persistent_server_applies_bw_limit_from_send() {
    let dir = temp_dir();
    let socket = dir.join("qsync.sock");
    let fake_ssh = fake_ssh(&dir);
    let mut server = ForegroundServer::start(&dir, &socket, &[]);
    let socket_arg = socket.to_str().unwrap();

    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 4 * 1024 * 1024);
    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--server-socket", socket_arg, "--bw-limit", "8m"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let elapsed = reported_sent_elapsed(&stderr);
    assert!(
        (0.4..=2.0).contains(&elapsed),
        "unexpected transfer elapsed {elapsed}s\nstderr={stderr}"
    );

    let output = server.stop();
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "stderr={stderr}");
    server.assert_exited();

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn real_binary_resumes_with_bw_limit_without_overwrite() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 12 * 1024 * 1024;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--bw-limit", "8m"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("resumed"), "stderr={stderr}");
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let elapsed = reported_sent_elapsed(&stderr);
    assert!(
        (0.4..=1.2).contains(&elapsed),
        "resumed transfer should only pace the remaining 4 MiB, got {elapsed}s\nstderr={stderr}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn bw_limit_reports_idle_timeout_warning_and_retries_with_larger_timeout() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 4 * 1024 * 1024);
    let fake_ssh = fake_ssh(&dir);

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--bw-limit", "4m", "--idle-timeout", "100ms"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "stderr={stderr}");
    assert!(
        stderr.contains("warning: --bw-limit"),
        "missing idle-timeout warning: {stderr}"
    );

    let output = send_command(
        &dir,
        &source,
        &format!("fake@127.0.0.1:{}", dest.display()),
        &fake_ssh,
        &["--bw-limit", "4m", "--idle-timeout", "2s"],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let elapsed = reported_sent_elapsed(&stderr);
    assert!(
        (0.8..=2.5).contains(&elapsed),
        "unexpected transfer elapsed {elapsed}s\nstderr={stderr}"
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_direct_tcp_works_without_reverse_forwarding() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "direct",
            "--protocol",
            "tcp",
            "--data-host",
            "127.0.0.1",
            "--tcp-socket-buffer",
            "1MiB",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_DENY_REMOTE_FORWARD", "1")
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        output.stdout.is_empty(),
        "unexpected stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 1, "unexpected fake ssh log: {lines:?}");
    let args = &lines[0].1;
    assert!(!args.contains(" -R "), "direct mode used -R: {args}");
    assert!(args.contains("--data-path 'direct'"), "{args}");
    assert!(args.contains("--protocol 'tcp'"), "{args}");
    assert!(args.contains("--data-host '127.0.0.1'"), "{args}");
    assert!(args.contains("--tcp-socket-buffer '1048576B'"), "{args}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_direct_quic_transfers_multi_connection() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "direct",
            "--protocol",
            "quic",
            "--data-bind",
            "127.0.0.1",
            "--data-host",
            "127.0.0.1",
            "--quic-connections",
            "2",
            "--quic-udp-buffer",
            "8MiB",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    let args = &lines[0].1;
    assert!(!args.contains(" -R "), "direct mode used -R: {args}");
    assert!(args.contains("--data-path 'direct'"), "{args}");
    assert!(args.contains("--protocol 'quic'"), "{args}");
    assert!(args.contains("--data-host '127.0.0.1'"), "{args}");
    assert!(args.contains("--quic-connections '2'"), "{args}");
    assert!(args.contains("--quic-udp-buffer '8388608B'"), "{args}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_auto_falls_back_to_reverse_tunnel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "auto",
            "--protocol",
            "tcp",
            "--data-bind",
            "127.0.0.1",
            "--data-host",
            "127.0.0.2",
            "--connect-timeout",
            "1s",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("falling back to SSH reverse tunnel"),
        "expected fallback log, stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 2, "unexpected fake ssh log: {lines:?}");
    let args = primary_receive_args(&lines);
    assert!(args.contains(" -R 127.0.0.1:"), "{args}");
    assert!(args.contains("--data-path 'auto'"), "{args}");
    assert!(args.contains("--data-host '127.0.0.2'"), "{args}");
    assert_eq!(connect_ports_from_args(args).len(), 2, "{args}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_auto_direct_succeeds_when_remote_forwarding_is_denied() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "auto",
            "--protocol",
            "tcp",
            "--data-bind",
            "127.0.0.1",
            "--data-host",
            "127.0.0.1",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .env("QSYNC_FAKE_SSH_DENY_REMOTE_FORWARD", "1")
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        !stderr.contains("falling back to SSH reverse tunnel"),
        "auto unexpectedly fell back, stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    let args = primary_receive_args(&lines);
    assert!(args.contains(" -R 127.0.0.1:"), "{args}");
    assert!(args.contains("--data-path 'auto'"), "{args}");
    assert!(args.contains("--data-host '127.0.0.1'"), "{args}");
    // Extra carriers fail under denied forwarding and degrade to primary.
    assert_eq!(connect_ports_from_args(args).len(), 1, "{args}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_direct_uses_ssh_connection_address() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &["--data-path", "direct", "--protocol", "tcp"],
    )
    .env("SSH_CONNECTION", "127.0.0.1 51000 127.0.0.1 22")
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_direct_resumes_from_existing_state() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "direct",
            "--protocol",
            "tcp",
            "--data-host",
            "127.0.0.1",
        ],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("resumed"), "stderr={stderr}");
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_direct_auto_protocol_transfers() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "direct",
            "--protocol",
            "auto",
            "--data-bind",
            "127.0.0.1",
            "--data-host",
            "127.0.0.1",
        ],
    )
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_direct_binds_requested_port_range() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let probe = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = probe.local_addr().unwrap().port();
    drop(probe);
    let range_start = port.saturating_sub(5);
    let range_end = range_start.saturating_add(10);
    let range = format!("{range_start}-{range_end}");

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "direct",
            "--protocol",
            "tcp",
            "--data-bind",
            "127.0.0.1",
            "--data-host",
            "127.0.0.1",
            "--port-range",
            &range,
            "--verbose",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    let marker = "sent receive ready port=";
    let marker_at = stderr
        .find(marker)
        .unwrap_or_else(|| panic!("no receive ready port in stderr: {stderr}"));
    let digits: String = stderr[marker_at + marker.len()..]
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    let bound = digits.parse::<u16>().unwrap();
    assert!(
        (range_start..=range_end).contains(&bound),
        "receive port {bound} is outside {range_start}-{range_end}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());

    let lines = ssh_log_lines(&log);
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_direct_fails_without_tunnel_fallback() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(
        &dir,
        &source,
        &dest,
        &fake_ssh,
        &[
            "--data-path",
            "direct",
            "--protocol",
            "tcp",
            "--data-bind",
            "127.0.0.1",
            "--data-host",
            "127.0.0.2",
            "--connect-timeout",
            "1s",
        ],
    )
    .env("QSYNC_FAKE_SSH_LOG", &log)
    .output()
    .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "stderr={stderr}");
    assert!(!dest.exists());
    let lines = ssh_log_lines(&log);
    assert_eq!(
        lines.len(),
        1,
        "direct mode unexpectedly retried: {lines:?}"
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_ssh_carriers_one_keeps_single_reverse_tunnel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &["--ssh-carriers", "1"])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 1, "unexpected fake ssh log: {lines:?}");
    let args = primary_receive_args(&lines);
    assert!(!args.contains(" -N "), "{args}");
    assert!(args.contains("ExitOnForwardFailure=yes"), "{args}");
    assert_eq!(connect_ports_from_args(args).len(), 1, "{args}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_ssh_carriers_auto_caps_at_three_and_round_robins_streams() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");
    let accept_log = dir.join("accepts.log");

    let output = receive_command_with_parallel(&dir, &source, &dest, &fake_ssh, 5, &[])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .env("QSYNC_FAKE_SSH_ACCEPT_LOG", &accept_log)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 3, "unexpected fake ssh log: {lines:?}");
    let extras: Vec<_> = lines
        .iter()
        .filter(|(_, args)| is_reverse_carrier_invocation(args))
        .collect();
    assert_eq!(extras.len(), 2, "expected two extra carriers: {lines:?}");
    for (_, args) in &extras {
        assert!(args.contains(" -N "), "{args}");
        assert!(args.contains("Compression=no"), "{args}");
        assert!(args.contains("ExitOnForwardFailure=yes"), "{args}");
    }
    let primary = primary_receive_args(&lines);
    let endpoints = connect_ports_from_args(primary);
    assert_eq!(endpoints.len(), 3, "{primary}");
    let extra_ports: Vec<u16> = extras
        .iter()
        .map(|(_, args)| carrier_forward_port(args))
        .collect();
    assert_eq!(&endpoints[1..], extra_ports.as_slice(), "{primary}");

    let mut accepts = HashMap::<u16, usize>::new();
    for line in fs::read_to_string(&accept_log).unwrap().lines() {
        *accepts.entry(line.parse::<u16>().unwrap()).or_default() += 1;
    }
    assert_eq!(accepts.get(&endpoints[0]).copied(), Some(2), "{accepts:?}");
    assert_eq!(accepts.get(&endpoints[1]).copied(), Some(2), "{accepts:?}");
    assert_eq!(accepts.get(&endpoints[2]).copied(), Some(1), "{accepts:?}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_extra_carrier_failure_degrades_to_primary() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &[])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .env("QSYNC_FAKE_SSH_EXTRA_EXIT", "255")
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("continuing with established carriers"),
        "expected degradation warning, stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    let extra_attempts = lines
        .iter()
        .filter(|(_, args)| is_reverse_carrier_invocation(args))
        .count();
    assert_eq!(
        extra_attempts, 3,
        "expected three extra attempts: {lines:?}"
    );
    let primary = primary_receive_args(&lines);
    assert_eq!(connect_ports_from_args(primary).len(), 1, "{primary}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_extra_carrier_retries_port_conflict() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");
    let fail_file = dir.join("extra-fail-count");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &[])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .env("QSYNC_FAKE_SSH_EXTRA_FAIL_FILE", &fail_file)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(
        stderr.contains("retrying with a new remote port"),
        "expected extra carrier retry warning, stderr={stderr}"
    );
    assert_eq!(fs::read(&source).unwrap(), fs::read(&dest).unwrap());

    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 3, "unexpected fake ssh log: {lines:?}");
    let extra_ports: Vec<u16> = lines
        .iter()
        .filter(|(_, args)| is_reverse_carrier_invocation(args))
        .map(|(_, args)| carrier_forward_port(args))
        .collect();
    assert_eq!(extra_ports.len(), 2, "{lines:?}");
    assert_ne!(extra_ports[0], extra_ports[1], "{lines:?}");
    let primary = primary_receive_args(&lines);
    assert_eq!(connect_ports_from_args(primary).len(), 2, "{primary}");
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_explicit_ssh_carriers_rejects_more_than_parallel() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 5 * 1024 * 1024 + 1234);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output = receive_command(&dir, &source, &dest, &fake_ssh, &["--ssh-carriers", "3"])
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(!output.status.success(), "stderr={stderr}");
    assert!(
        stderr.contains("--ssh-carriers 3 requires --parallel >= 3"),
        "stderr={stderr}"
    );
    assert!(!dest.exists());
    assert!(
        !log.exists(),
        "SSH unexpectedly spawned: {:?}",
        ssh_log_lines(&log)
    );

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_multi_carrier_resumes_from_existing_state() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    let chunk_size = 4 * 1024 * 1024;
    let size = 9 * 1024 * 1024 + 1234;
    write_pattern(&source, size);
    let data = fs::read(&source).unwrap();
    fs::write(sidecar(&dest, ".qsync.part"), &data).unwrap();
    write_partial_meta(&source, &dest, chunk_size as u32, &[0, 1]);
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let output =
        receive_command_with_parallel(&dir, &source, &dest, &fake_ssh, 3, &["--ssh-carriers", "3"])
            .env("QSYNC_FAKE_SSH_LOG", &log)
            .output()
            .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("resumed"), "stderr={stderr}");
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let lines = ssh_log_lines(&log);
    assert_eq!(lines.len(), 3, "unexpected fake ssh log: {lines:?}");
    assert_eq!(
        connect_ports_from_args(primary_receive_args(&lines)).len(),
        3
    );
    assert_logged_processes_exited(&lines);

    fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn receive_multi_carrier_resumes_after_kill() {
    let dir = temp_dir();
    let source = dir.join("source.bin");
    let dest = dir.join("dest.bin");
    write_pattern(&source, 16 * 1024 * 1024);
    let data = fs::read(&source).unwrap();
    let fake_ssh = fake_ssh(&dir);
    let log = dir.join("fake-ssh.log");

    let mut command = receive_command(&dir, &source, &dest, &fake_ssh, &["--bw-limit", "8m"]);
    command
        .env("QSYNC_FAKE_SSH_LOG", &log)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn().unwrap();

    let meta_path = sidecar(&dest, ".qsync.meta");
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        if let Ok(bytes) = fs::read(&meta_path) {
            if let Ok(decoded) = TransferMeta::decode_file(&bytes) {
                if decoded.meta.completed_chunks() >= 1 {
                    break;
                }
            }
        }
        if let Ok(Some(status)) = child.try_wait() {
            panic!("receive exited before the first checkpoint: {status}");
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for the first receive checkpoint");
        }
        thread::sleep(Duration::from_millis(10));
    }

    child.kill().unwrap();
    let output = child.wait_with_output().unwrap();
    assert!(
        !output.status.success(),
        "killed receive unexpectedly succeeded"
    );
    assert!(sidecar(&dest, ".qsync.part").exists());
    assert!(!dest.exists());

    let killed_lines = ssh_log_lines(&log);
    assert_eq!(
        killed_lines.len(),
        2,
        "unexpected fake ssh log: {killed_lines:?}"
    );
    wait_logged_processes_exited(&killed_lines);

    let second_log = dir.join("fake-ssh-second.log");
    let output = receive_command(&dir, &source, &dest, &fake_ssh, &[])
        .env("QSYNC_FAKE_SSH_LOG", &second_log)
        .output()
        .unwrap();
    let stderr = strip_ansi(&String::from_utf8_lossy(&output.stderr));
    assert!(
        output.status.success(),
        "resume failed: status={:?}\nstdout={}\nstderr={stderr}",
        output.status,
        String::from_utf8_lossy(&output.stdout)
    );
    assert!(stderr.contains("resumed"), "stderr={stderr}");
    assert_eq!(fs::read(&dest).unwrap(), data);
    assert!(!sidecar(&dest, ".qsync.part").exists());
    assert!(!sidecar(&dest, ".qsync.meta").exists());
    let second_lines = ssh_log_lines(&second_log);
    assert_eq!(
        second_lines.len(),
        2,
        "unexpected fake ssh log: {second_lines:?}"
    );
    assert_logged_processes_exited(&second_lines);

    fs::remove_dir_all(&dir).unwrap();
}
