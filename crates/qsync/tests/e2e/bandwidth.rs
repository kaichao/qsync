use super::common::*;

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
