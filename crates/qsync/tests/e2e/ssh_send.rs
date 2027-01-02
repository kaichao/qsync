use super::common::*;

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
