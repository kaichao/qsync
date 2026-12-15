#![cfg(unix)]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use qsync_core::checkpoint::{SourceIdentity, TransferMeta};
use qsync_core::checksum::{ChunkHasher, frame_checksum};
use qsync_core::chunk::ChunkPlan;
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
    listener = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    listener.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
    listener.bind((local_host, int(local_port)))
    listener.listen(128)
    remote_addr = (remote_host, int(remote_port))
    while True:
        client, _ = listener.accept()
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
while [ "$#" -gt 0 ]; do
    case "$1" in
        -o)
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
    if [ -n "${{QSYNC_FAKE_SSH_TUNNEL_EXIT:-}}" ]; then
        exit "${{QSYNC_FAKE_SSH_TUNNEL_EXIT}}"
    fi
    if [ -z "$forward" ]; then
        exit 1
    fi
    exec python3 {forwarder} "$forward"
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
        "2",
        "--chunk-size",
        "4MiB",
    ]);
    command.args(extra_args);
    command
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
    assert_eq!(lines.len(), 2, "unexpected fake ssh log: {lines:?}");
    let control = lines
        .iter()
        .find(|(_, args)| !is_tunnel_invocation(args))
        .expect("missing control ssh invocation");
    let tunnel = lines
        .iter()
        .find(|(_, args)| is_tunnel_invocation(args))
        .expect("missing tunnel ssh invocation");
    assert!(control.1.contains("--transport tcp"), "{}", control.1);
    assert!(
        tunnel.1.contains("-o ExitOnForwardFailure=yes"),
        "{}",
        tunnel.1
    );
    assert!(tunnel.1.contains(" -- fake@127.0.0.1"), "{}", tunnel.1);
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
    assert_eq!(lines.len(), 2, "unexpected fake ssh log: {lines:?}");
    assert_eq!(
        lines
            .iter()
            .filter(|(_, args)| is_tunnel_invocation(args))
            .count(),
        1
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
    assert!(
        (1..=3).contains(&tunnel_count),
        "unexpected tunnel attempts: {lines:?}"
    );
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
