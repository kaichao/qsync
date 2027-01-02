use super::common::*;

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
