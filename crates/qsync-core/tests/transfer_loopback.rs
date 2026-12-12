use std::fs::File;
use std::io::Write;
use std::net::{TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use qsync_core::Bitmap;
use qsync_core::checkpoint::{SourceIdentity, TransferMeta};
use qsync_core::checksum::{ChunkHasher, frame_checksum};
use qsync_core::chunk::ChunkPlan;
use qsync_core::protocol::frame::MAX_FRAME_PAYLOAD;
use qsync_core::transfer::DataStream;
use qsync_core::transfer::receiver::{Receiver, ReceiverOptions};
use qsync_core::transfer::sender::{SenderOptions, send, send_streams};

fn temp_dir() -> PathBuf {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let path = std::env::temp_dir().join(format!(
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
