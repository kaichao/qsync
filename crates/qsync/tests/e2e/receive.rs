use super::common::*;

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
