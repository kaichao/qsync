use super::common::*;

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
