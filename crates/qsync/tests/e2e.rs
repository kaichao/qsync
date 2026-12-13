#![cfg(unix)]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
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

fn fake_ssh(dir: &Path) -> PathBuf {
    let fake_ssh = dir.join("ssh");
    fs::write(
        &fake_ssh,
        "#!/bin/sh\nwhile [ \"$1\" != \"--\" ]; do shift; done\nshift\nshift\nexec sh -c \"$*\"\n",
    )
    .unwrap();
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
