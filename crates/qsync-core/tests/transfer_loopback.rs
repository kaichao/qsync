use std::fs::File;
use std::io::{BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qsync_core::Bitmap;
use qsync_core::checkpoint::{SourceIdentity, TransferMeta};
use qsync_core::checksum::{ChunkHasher, frame_checksum};
use qsync_core::chunk::ChunkPlan;
use qsync_core::protocol::frame::{self, FrameReader, FrameType, MAX_FRAME_PAYLOAD};
use qsync_core::transfer::DataStream;
use qsync_core::transfer::receiver::{Receiver, ReceiverOptions, ReceiverStats, ReceiverWriteMode};
use qsync_core::transfer::sender::{SenderOptions, send, send_streams};

fn temp_dir() -> PathBuf {
    temp_dir_in(&std::env::temp_dir())
}

fn temp_dir_in(base: &Path) -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = base.join(format!(
        "qsync-transfer-test-{}-{nanos}",
        std::process::id()
    ));
    std::fs::create_dir_all(&path).unwrap();
    path
}

fn fill_pattern(bytes: &mut [u8]) {
    let mut state = 0x1234_5678_9abc_def0u64;
    for byte in bytes {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        *byte = (state >> 24) as u8;
    }
}

#[test]
fn loopback_transfer_builds_destination_and_removes_state() {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let size = 5 * 1024 * 1024 + 1234;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    let mut source = File::create(&source_path).unwrap();
    source.write_all(&data).unwrap();
    source.sync_all().unwrap();
    drop(source);

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source_identity = SourceIdentity::from_metadata(&metadata).unwrap();
    let token = [0x5au8; 32];
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: 4 * 1024 * 1024,
        file_size: size as u64,
        source: source_identity,
        overwrite: false,
        parallel: 2,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(30),
        token,
    })
    .unwrap();
    let config = receiver.config();
    assert_eq!(config.chunk_size, 4 * 1024 * 1024);
    assert!(!config.bitmap.is_complete());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let receiver_handle = thread::spawn(move || {
        let run_stats = receiver.run(listener).unwrap();
        let finish_stats = receiver.finish().unwrap();
        tx.send((run_stats, finish_stats, receiver.dest_path().to_path_buf()))
            .unwrap();
    });

    let mut streams = Vec::new();
    for _ in 0..2 {
        streams.push(TcpStream::connect(("127.0.0.1", port)).unwrap());
    }
    let sender_stats = send(
        SenderOptions {
            source: source_path.clone(),
            expected_source: source_identity,
            chunk_size: config.chunk_size,
            parallel: 2,
            inflight: 2,
            resume_bitmap: config.bitmap,
            transfer_id: config.transfer_id,
            token,
            progress: None,
            blake3: true,
            bw_limit: None,
        },
        streams,
    )
    .unwrap();
    assert_eq!(sender_stats.total_chunks, 2);
    assert_eq!(sender_stats.resumed_chunks, 0);
    assert_eq!(sender_stats.bytes_sent, size as u64);
    assert_eq!(sender_stats.blake3, Some(blake3::hash(&data)));

    let (run_stats, finish_stats, finished_path) = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("receiver did not finish");
    receiver_handle.join().unwrap();
    assert_eq!(run_stats.completed_chunks, 2);
    assert_eq!(finish_stats.completed_chunks, 2);
    assert_eq!(finished_path, dest_path);
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    std::fs::remove_dir_all(&dir).unwrap();
}

#[cfg(unix)]
fn unix_data_stream(stream: std::os::unix::net::UnixStream) -> DataStream {
    use std::net::Shutdown;

    let writer = stream.try_clone().unwrap();
    let finish_control = stream.try_clone().unwrap();
    let shutdown_control = stream.try_clone().unwrap();
    DataStream::with_hooks(
        Box::new(stream),
        Box::new(writer),
        Arc::new(move || {
            let _ = finish_control.shutdown(Shutdown::Write);
        }),
        Arc::new(move || {
            let _ = shutdown_control.shutdown(Shutdown::Both);
        }),
    )
}

#[cfg(unix)]
#[test]
fn generic_streams_transfer_without_tcp() {
    use std::os::unix::net::UnixStream;

    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let size = 5 * 1024 * 1024 + 1234;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source_identity = SourceIdentity::from_metadata(&metadata).unwrap();
    let token = [0x91u8; 32];
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: 4 * 1024 * 1024,
        file_size: size as u64,
        source: source_identity,
        overwrite: false,
        parallel: 2,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(30),
        token,
    })
    .unwrap();
    let config = receiver.config();

    let mut sender_streams = Vec::with_capacity(2);
    let mut receiver_streams = Vec::with_capacity(2);
    for _ in 0..2 {
        let (sender_side, receiver_side) = UnixStream::pair().unwrap();
        sender_streams.push(unix_data_stream(sender_side));
        receiver_streams.push(unix_data_stream(receiver_side));
    }

    let (tx, rx) = mpsc::channel();
    let receiver_handle = thread::spawn(move || {
        let run_stats = receiver.run_streams(receiver_streams).unwrap();
        let finish_stats = receiver.finish().unwrap();
        tx.send((run_stats, finish_stats, receiver.dest_path().to_path_buf()))
            .unwrap();
    });

    let sender_stats = send_streams(
        SenderOptions {
            source: source_path,
            expected_source: source_identity,
            chunk_size: config.chunk_size,
            parallel: 2,
            inflight: 2,
            resume_bitmap: config.bitmap,
            transfer_id: config.transfer_id,
            token,
            progress: None,
            blake3: true,
            bw_limit: None,
        },
        sender_streams,
    )
    .unwrap();
    assert_eq!(sender_stats.bytes_sent, size as u64);
    assert_eq!(sender_stats.blake3, Some(blake3::hash(&data)));

    let (run_stats, finish_stats, finished_path) = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("receiver did not finish");
    receiver_handle.join().unwrap();
    assert_eq!(run_stats.completed_chunks, 2);
    assert_eq!(finish_stats.completed_chunks, 2);
    assert_eq!(finished_path, dest_path);
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn tcp_loopback_streams_throughput_regression() {
    const SIZE: usize = 16 * 1024 * 1024;
    const MIN_MIB_S: f64 = 5.0;

    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let mut data = vec![0u8; SIZE];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source_identity = SourceIdentity::from_metadata(&metadata).unwrap();
    let token = [0x92u8; 32];
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: 4 * 1024 * 1024,
        file_size: SIZE as u64,
        source: source_identity,
        overwrite: false,
        parallel: 2,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 4 * 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(30),
        token,
    })
    .unwrap();
    let config = receiver.config();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let receiver_handle = thread::spawn(move || {
        let mut streams = Vec::with_capacity(2);
        for _ in 0..2 {
            let (stream, _) = listener.accept().unwrap();
            streams.push(DataStream::from_tcp(stream).unwrap());
        }
        let run_stats = receiver.run_streams(streams).unwrap();
        let finish_stats = receiver.finish().unwrap();
        tx.send((run_stats, finish_stats)).unwrap();
    });

    let mut streams = Vec::with_capacity(2);
    for _ in 0..2 {
        let stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
        streams.push(DataStream::from_tcp(stream).unwrap());
    }
    let sender_stats = send_streams(
        SenderOptions {
            source: source_path,
            expected_source: source_identity,
            chunk_size: config.chunk_size,
            parallel: 2,
            inflight: 2,
            resume_bitmap: config.bitmap,
            transfer_id: config.transfer_id,
            token,
            progress: None,
            blake3: false,
            bw_limit: None,
        },
        streams,
    )
    .unwrap();
    assert_eq!(sender_stats.bytes_sent, SIZE as u64);
    let elapsed = sender_stats.elapsed.as_secs_f64();
    assert!(elapsed > 0.0, "sender elapsed time is zero");
    let mib_s = SIZE as f64 / (1024.0 * 1024.0) / elapsed;
    assert!(
        mib_s >= MIN_MIB_S,
        "loopback throughput regressed: {mib_s:.1} MiB/s < {MIN_MIB_S} MiB/s"
    );

    let (run_stats, finish_stats) = rx
        .recv_timeout(Duration::from_secs(60))
        .expect("receiver did not finish");
    receiver_handle.join().unwrap();
    assert_eq!(run_stats.completed_chunks, 4);
    assert_eq!(finish_stats.completed_chunks, 4);
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn complete_meta_skips_data_connections_and_removes_meta() {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let size = 5 * 1024 * 1024 + 1234;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();
    std::fs::write(&dest_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source = SourceIdentity::from_metadata(&metadata).unwrap();
    let plan = ChunkPlan::new(size as u64, 4 * 1024 * 1024).unwrap();
    let mut meta = TransferMeta::new([7u8; 16], plan, source).unwrap();
    for id in 0..plan.chunk_count() {
        meta.set_chunk_committed(id, [id as u8; 32]).unwrap();
    }
    let meta_path = dir.join("dest.bin.qsync.meta");
    std::fs::write(&meta_path, meta.encode().unwrap()).unwrap();

    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: 16 * 1024 * 1024,
        file_size: size as u64,
        source,
        overwrite: false,
        parallel: 2,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(1),
        idle_timeout: Duration::from_secs(30),
        token: [0x33; 32],
    })
    .unwrap();
    assert!(receiver.config().bitmap.is_complete());
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stats = receiver.run(listener).unwrap();
    assert!(stats.already_committed);
    let stats = receiver.finish().unwrap();
    assert_eq!(stats.completed_chunks, plan.chunk_count());
    assert!(!meta_path.exists());
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn cancel_shuts_down_blocked_data_connection() {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let size = 4 * 1024 * 1024;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source = SourceIdentity::from_metadata(&metadata).unwrap();
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path,
        requested_chunk_size: 4 * 1024 * 1024,
        file_size: size as u64,
        source,
        overwrite: false,
        parallel: 1,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(30),
        token: [0x55; 32],
    })
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let cancel = Arc::new(AtomicBool::new(false));
    let cancel_thread = Arc::clone(&cancel);
    let handle = thread::spawn(move || receiver.run_with_cancel(listener, cancel_thread));

    let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    thread::sleep(Duration::from_millis(100));
    cancel.store(true, Ordering::SeqCst);
    let result = handle.join().unwrap();
    assert!(result.is_err(), "cancelled receiver should return an error");

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn idle_timeout_aborts_blocked_data_connection() {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let size = 4 * 1024 * 1024;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source = SourceIdentity::from_metadata(&metadata).unwrap();
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path,
        requested_chunk_size: 4 * 1024 * 1024,
        file_size: size as u64,
        source,
        overwrite: false,
        parallel: 1,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_millis(300),
        token: [0x66; 32],
    })
    .unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let cancel = Arc::new(AtomicBool::new(false));
    let handle = thread::spawn(move || receiver.run_with_cancel(listener, cancel));

    let _client = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let started = Instant::now();
    let result = handle.join().unwrap();
    assert!(result.is_err(), "idle receiver should return an error");
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "idle timeout should abort promptly"
    );

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn complete_meta_with_part_renames_without_data_connections() {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let part_path = dir.join("dest.bin.qsync.part");
    let size = 5 * 1024 * 1024 + 1234;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();
    std::fs::write(&part_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source = SourceIdentity::from_metadata(&metadata).unwrap();
    let plan = ChunkPlan::new(size as u64, 4 * 1024 * 1024).unwrap();
    let mut meta = TransferMeta::new([8u8; 16], plan, source).unwrap();
    for id in 0..plan.chunk_count() {
        meta.set_chunk_committed(id, [id as u8; 32]).unwrap();
    }
    let meta_path = dir.join("dest.bin.qsync.meta");
    std::fs::write(&meta_path, meta.encode().unwrap()).unwrap();

    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: 16 * 1024 * 1024,
        file_size: size as u64,
        source,
        overwrite: false,
        parallel: 2,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(1),
        idle_timeout: Duration::from_secs(30),
        token: [0x44; 32],
    })
    .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stats = receiver.run(listener).unwrap();
    assert!(!stats.already_committed);
    receiver.finish().unwrap();
    assert!(!part_path.exists());
    assert!(!meta_path.exists());
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);

    std::fs::remove_dir_all(&dir).unwrap();
}

fn chunk_hash(data: &[u8]) -> [u8; 32] {
    let mut hasher = ChunkHasher::new();
    for payload in data.chunks(MAX_FRAME_PAYLOAD) {
        hasher.update_frame(&frame_checksum(payload));
    }
    hasher.finalize()
}

#[test]
fn hard_link_fallback_crash_between_link_and_unlink_resumes() {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let part_path = dir.join("dest.bin.qsync.part");
    let meta_path = dir.join("dest.bin.qsync.meta");
    let size = 5 * 1024 * 1024 + 1234;
    let chunk_size = 4 * 1024 * 1024;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();
    std::fs::write(&part_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source = SourceIdentity::from_metadata(&metadata).unwrap();
    let plan = ChunkPlan::new(size as u64, chunk_size).unwrap();
    let mut meta = TransferMeta::new([0x79; 16], plan, source).unwrap();
    for chunk in plan.iter() {
        let start = chunk.offset as usize;
        let end = start + chunk.length as usize;
        meta.set_chunk_committed(chunk.id, chunk_hash(&data[start..end]))
            .unwrap();
    }
    std::fs::write(&meta_path, meta.encode().unwrap()).unwrap();

    // State left by the link/unlink fallback if the process stops between the
    // two steps: both names point at the same inode.
    std::fs::hard_link(&part_path, &dest_path).unwrap();

    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: chunk_size,
        file_size: size as u64,
        source,
        overwrite: false,
        parallel: 2,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(1),
        idle_timeout: Duration::from_secs(30),
        token: [0x7a; 32],
    })
    .unwrap();
    assert!(receiver.config().bitmap.is_complete());

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let stats = receiver.run(listener).unwrap();
    assert!(stats.already_committed);
    receiver.finish().unwrap();
    assert!(!part_path.exists());
    assert!(!meta_path.exists());
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);

    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn stale_sender_bitmap_resends_committed_chunk_idempotently() {
    stale_sender_bitmap_resends_committed_chunk_idempotently_with(ReceiverWriteMode::Buffered);
    stale_sender_bitmap_resends_committed_chunk_idempotently_with(ReceiverWriteMode::Direct);
}

fn stale_sender_bitmap_resends_committed_chunk_idempotently_with(write_mode: ReceiverWriteMode) {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let part_path = dir.join("dest.bin.qsync.part");
    let meta_path = dir.join("dest.bin.qsync.meta");
    let size = 5 * 1024 * 1024 + 1234;
    let chunk_size = 4 * 1024 * 1024;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();
    std::fs::write(&part_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source = SourceIdentity::from_metadata(&metadata).unwrap();
    let plan = ChunkPlan::new(size as u64, chunk_size).unwrap();
    let committed = plan.chunk(0).unwrap();
    let mut meta = TransferMeta::new([0x77; 16], plan, source).unwrap();
    meta.set_chunk_committed(0, chunk_hash(&data[..committed.length as usize]))
        .unwrap();
    std::fs::write(&meta_path, meta.encode().unwrap()).unwrap();

    let token = [0x78; 32];
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: chunk_size,
        file_size: size as u64,
        source,
        overwrite: false,
        parallel: 2,
        write_mode,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(5),
        idle_timeout: Duration::from_secs(30),
        token,
    })
    .unwrap();
    let config = receiver.config();
    assert_eq!(config.completed_chunks(), 1);

    // The sender's bitmap is stale: it believes chunk 0 was not committed,
    // which is equivalent to the sender never seeing the ACK_COMMIT.
    let mut stale_bytes = config.bitmap.as_bytes().to_vec();
    stale_bytes[0] &= !1u8;
    let stale_bitmap = Bitmap::from_bytes(config.bitmap.chunk_count(), stale_bytes).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let receiver_handle = thread::spawn(move || {
        let run_stats = receiver.run(listener).unwrap();
        let finish_stats = receiver.finish().unwrap();
        tx.send((run_stats, finish_stats, receiver.dest_path().to_path_buf()))
            .unwrap();
    });

    let mut streams = Vec::new();
    for _ in 0..2 {
        streams.push(TcpStream::connect(("127.0.0.1", port)).unwrap());
    }
    let sender_stats = send(
        SenderOptions {
            source: source_path,
            expected_source: source,
            chunk_size: config.chunk_size,
            parallel: 2,
            inflight: 2,
            resume_bitmap: stale_bitmap,
            transfer_id: config.transfer_id,
            token,
            progress: None,
            blake3: false,
            bw_limit: None,
        },
        streams,
    )
    .unwrap();
    assert_eq!(sender_stats.bytes_sent, size as u64);
    assert_eq!(sender_stats.resumed_chunks, 0);

    let (run_stats, finish_stats, finished_path) = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("receiver did not finish");
    receiver_handle.join().unwrap();
    assert_eq!(run_stats.duplicate_bytes, committed.length as u64);
    assert_eq!(run_stats.completed_chunks, plan.chunk_count());
    assert_eq!(finish_stats.completed_chunks, plan.chunk_count());
    assert_eq!(finished_path, dest_path);
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);
    assert!(!part_path.exists());
    assert!(!meta_path.exists());

    std::fs::remove_dir_all(&dir).unwrap();
}

fn run_loopback_case(
    size: usize,
    parallel: usize,
    inflight: usize,
    checkpoint_bytes: u64,
    checkpoint_interval: Duration,
    max_elapsed: Option<Duration>,
) {
    run_loopback_case_with_mode(
        size,
        parallel,
        inflight,
        checkpoint_bytes,
        checkpoint_interval,
        max_elapsed,
        ReceiverWriteMode::Buffered,
    );
}

#[allow(clippy::too_many_arguments)]
fn run_loopback_case_with_mode(
    size: usize,
    parallel: usize,
    inflight: usize,
    checkpoint_bytes: u64,
    checkpoint_interval: Duration,
    max_elapsed: Option<Duration>,
    write_mode: ReceiverWriteMode,
) {
    run_loopback_case_with_mode_in(
        &std::env::temp_dir(),
        size,
        parallel,
        inflight,
        checkpoint_bytes,
        checkpoint_interval,
        max_elapsed,
        write_mode,
    );
}

#[allow(clippy::too_many_arguments)]
fn run_loopback_case_with_mode_in(
    base: &Path,
    size: usize,
    parallel: usize,
    inflight: usize,
    checkpoint_bytes: u64,
    checkpoint_interval: Duration,
    max_elapsed: Option<Duration>,
    write_mode: ReceiverWriteMode,
) -> (ReceiverStats, ReceiverStats) {
    let dir = temp_dir_in(base);
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source_identity = SourceIdentity::from_metadata(&metadata).unwrap();
    let token = [0x93u8; 32];
    let chunk_size = 4 * 1024 * 1024u32;
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: chunk_size,
        file_size: size as u64,
        source: source_identity,
        overwrite: false,
        parallel,
        write_mode,
        checkpoint_bytes,
        checkpoint_interval,
        accept_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(30),
        token,
    })
    .unwrap();
    let config = receiver.config();
    let plan = ChunkPlan::new(size as u64, chunk_size).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let receiver_handle = thread::spawn(move || {
        let run_stats = receiver.run(listener).unwrap();
        let finish_stats = receiver.finish().unwrap();
        tx.send((run_stats, finish_stats)).unwrap();
    });

    let mut streams = Vec::with_capacity(parallel);
    for _ in 0..parallel {
        streams.push(TcpStream::connect(("127.0.0.1", port)).unwrap());
    }
    let started = Instant::now();
    let sender_stats = send(
        SenderOptions {
            source: source_path,
            expected_source: source_identity,
            chunk_size: config.chunk_size,
            parallel,
            inflight,
            resume_bitmap: config.bitmap,
            transfer_id: config.transfer_id,
            token,
            progress: None,
            blake3: false,
            bw_limit: None,
        },
        streams,
    )
    .unwrap();
    let elapsed = started.elapsed();
    if let Some(limit) = max_elapsed {
        assert!(
            elapsed < limit,
            "pipelined transfer took {elapsed:?}, expected under {limit:?}"
        );
    }
    assert_eq!(sender_stats.bytes_sent, size as u64);

    let (run_stats, finish_stats) = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("receiver did not finish");
    receiver_handle.join().unwrap();
    assert_eq!(run_stats.completed_chunks, plan.chunk_count());
    assert_eq!(finish_stats.completed_chunks, plan.chunk_count());
    if write_mode == ReceiverWriteMode::Buffered {
        assert_eq!(run_stats.write_mode, ReceiverWriteMode::Buffered);
        assert_eq!(finish_stats.write_mode, ReceiverWriteMode::Buffered);
    }
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);
    assert!(!dir.join("dest.bin.qsync.part").exists());
    assert!(!dir.join("dest.bin.qsync.meta").exists());

    std::fs::remove_dir_all(&dir).unwrap();
    (run_stats, finish_stats)
}

#[test]
fn direct_loopback_handles_parallel_chunks_and_tail() {
    run_loopback_case_with_mode(
        17 * 1024 * 1024 + 1234,
        4,
        2,
        4 * 1024 * 1024,
        Duration::from_millis(50),
        None,
        ReceiverWriteMode::Direct,
    );
}

#[test]
fn direct_loopback_single_worker_reports_buffered() {
    let (run_stats, finish_stats) = run_loopback_case_with_mode_in(
        &std::env::temp_dir(),
        5 * 1024 * 1024 + 1234,
        1,
        2,
        4 * 1024 * 1024,
        Duration::from_millis(50),
        None,
        ReceiverWriteMode::Direct,
    );
    assert_eq!(run_stats.write_mode, ReceiverWriteMode::Buffered);
    assert_eq!(finish_stats.write_mode, ReceiverWriteMode::Buffered);
}

#[cfg(target_os = "linux")]
fn is_tmpfs(path: &Path) -> bool {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    const TMPFS_MAGIC: i64 = 0x0102_1994;
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    let mut stats: libc::statfs = unsafe { std::mem::zeroed() };
    let result = unsafe { libc::statfs(path.as_ptr(), &mut stats) };
    result == 0 && stats.f_type as i64 == TMPFS_MAGIC
}

#[cfg(target_os = "linux")]
#[test]
fn direct_loopback_matches_tmpfs_support_or_falls_back() {
    let shm = Path::new("/dev/shm");
    if !is_tmpfs(shm) {
        return;
    }
    let probe = shm.join(format!(
        "qsync-direct-probe-{}-{}.bin",
        std::process::id(),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    std::fs::write(&probe, b"").unwrap();
    let supported = qsync_core::fileio::open_direct_write(&probe).is_ok();
    std::fs::remove_file(&probe).ok();
    let expected = if supported {
        ReceiverWriteMode::Direct
    } else {
        ReceiverWriteMode::Buffered
    };
    let (run_stats, finish_stats) = run_loopback_case_with_mode_in(
        shm,
        17 * 1024 * 1024 + 1234,
        4,
        2,
        4 * 1024 * 1024,
        Duration::from_millis(50),
        None,
        ReceiverWriteMode::Direct,
    );
    assert_eq!(run_stats.write_mode, expected);
    assert_eq!(finish_stats.write_mode, expected);
}

#[test]
fn coordinator_ack_unblocks_single_connection_inflight_one() {
    run_loopback_case(
        5 * 1024 * 1024 + 1234,
        1,
        1,
        1024 * 1024 * 1024,
        Duration::from_secs(10),
        Some(Duration::from_secs(5)),
    );
}

#[test]
fn pipelined_chunks_overlap_commit_and_ack() {
    run_loopback_case(
        9 * 1024 * 1024 + 1234,
        1,
        2,
        4 * 1024 * 1024,
        Duration::from_millis(50),
        None,
    );
    run_loopback_case(
        13 * 1024 * 1024 + 1234,
        2,
        2,
        16 * 1024 * 1024,
        Duration::from_millis(100),
        None,
    );
}

#[test]
fn ack_commit_is_sent_only_after_meta_is_persisted() {
    let dir = temp_dir();
    let source_path = dir.join("source.bin");
    let dest_path = dir.join("dest.bin");
    let size = 5 * 1024 * 1024 + 1234usize;
    let chunk_size = 4 * 1024 * 1024u32;
    let mut data = vec![0u8; size];
    fill_pattern(&mut data);
    std::fs::write(&source_path, &data).unwrap();

    let metadata = std::fs::metadata(&source_path).unwrap();
    let source = SourceIdentity::from_metadata(&metadata).unwrap();
    let token = [0x6bu8; 32];
    let receiver = Receiver::prepare(ReceiverOptions {
        dest_path: dest_path.clone(),
        requested_chunk_size: chunk_size,
        file_size: size as u64,
        source,
        overwrite: false,
        parallel: 1,
        write_mode: ReceiverWriteMode::Buffered,
        checkpoint_bytes: 1024 * 1024,
        checkpoint_interval: Duration::from_millis(50),
        accept_timeout: Duration::from_secs(30),
        idle_timeout: Duration::from_secs(30),
        token,
    })
    .unwrap();
    let config = receiver.config();
    let plan = ChunkPlan::new(size as u64, chunk_size).unwrap();

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = mpsc::channel();
    let receiver_handle = thread::spawn(move || {
        let run_stats = receiver.run(listener).unwrap();
        let finish_stats = receiver.finish().unwrap();
        tx.send((run_stats, finish_stats)).unwrap();
    });

    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let mut reader = FrameReader::new(BufReader::new(stream.try_clone().unwrap()));
    let mut auth = [0u8; 48];
    auth[..16].copy_from_slice(&config.transfer_id);
    auth[16..].copy_from_slice(&token);
    frame::write_frame(&mut stream, FrameType::Auth, 0, 0, &auth).unwrap();
    let response = reader.next_frame().unwrap().unwrap();
    assert_eq!(response.header.frame_type, FrameType::AuthOk);

    let meta_path = dir.join("dest.bin.qsync.meta");
    for chunk in plan.iter() {
        let start = chunk.offset as usize;
        let end = start + chunk.length as usize;
        let chunk_data = &data[start..end];
        let mut sent = 0usize;
        while sent < chunk_data.len() {
            let len = (chunk_data.len() - sent).min(MAX_FRAME_PAYLOAD);
            frame::write_frame(
                &mut stream,
                FrameType::ChunkData,
                chunk.id,
                chunk.offset + sent as u64,
                &chunk_data[sent..sent + len],
            )
            .unwrap();
            sent += len;
        }

        let ack = reader.next_frame().unwrap().unwrap();
        assert_eq!(ack.header.frame_type, FrameType::AckCommit);
        let ids = frame::decode_ack_commit(ack.payload).unwrap();
        assert_eq!(ids, vec![chunk.id]);

        let meta_bytes = std::fs::read(&meta_path).unwrap();
        let meta = TransferMeta::decode(&meta_bytes).unwrap();
        assert!(
            meta.is_chunk_committed(chunk.id).unwrap(),
            "ACK arrived before chunk {} was persisted in meta",
            chunk.id
        );
        if chunk.id + 1 < plan.chunk_count() {
            assert!(!meta.is_chunk_committed(chunk.id + 1).unwrap());
        }
    }

    stream.shutdown(std::net::Shutdown::Write).unwrap();
    drop(reader);
    drop(stream);
    let (run_stats, finish_stats) = rx
        .recv_timeout(Duration::from_secs(30))
        .expect("receiver did not finish");
    receiver_handle.join().unwrap();
    assert_eq!(run_stats.completed_chunks, plan.chunk_count());
    assert_eq!(finish_stats.completed_chunks, plan.chunk_count());
    assert_eq!(std::fs::read(&dest_path).unwrap(), data);

    std::fs::remove_dir_all(&dir).unwrap();
}
