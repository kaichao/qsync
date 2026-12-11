#![cfg(unix)]

use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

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
