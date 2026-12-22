//! Prototype C1 receiver write path.
//!
//! Worker threads submit validated frame payloads to one dedicated writer
//! thread. The writer serializes `pwrite` calls and merges adjacent frames in
//! each bounded batch. The `.part` layout, checkpoint and meta semantics are
//! unchanged.

use std::fs::File;
use std::sync::mpsc::{self, Receiver as MpscReceiver, Sender, SyncSender, TryRecvError};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};

use crate::config::{RECEIVER_SINGLE_WRITER_BATCH_BYTES, RECEIVER_SINGLE_WRITER_INFLIGHT_FRAMES};
use crate::error::{ErrorCode, QsyncError, Result};
use crate::fileio::write_all_at;

/// Maximum unacknowledged frames a worker may queue to the writer.
pub(crate) const MAX_INFLIGHT_PER_WORKER: usize = RECEIVER_SINGLE_WRITER_INFLIGHT_FRAMES;
/// Maximum bytes merged into one writing batch.
const MAX_BATCH_BYTES: usize = RECEIVER_SINGLE_WRITER_BATCH_BYTES;
/// Bound the number of tiny requests drained into one batch.
const MAX_BATCH_REQUESTS: usize = 32;

pub(crate) fn queue_capacity(parallel: usize) -> usize {
    parallel.max(1).saturating_mul(MAX_INFLIGHT_PER_WORKER)
}

#[derive(Debug, Clone)]
struct WriteFailure {
    code: ErrorCode,
    message: String,
}

impl WriteFailure {
    fn new(err: &QsyncError) -> Self {
        Self {
            code: err.code(),
            message: err.to_string(),
        }
    }

    fn to_error(&self) -> QsyncError {
        QsyncError::from_code(self.code.as_u32(), self.message.clone())
    }
}

type WriteAck = std::result::Result<(), WriteFailure>;

struct WriteRequest {
    offset: u64,
    data: Vec<u8>,
    reply: Sender<WriteAck>,
}

/// Completion handle for one queued frame.
pub(crate) struct WriteHandle {
    reply: MpscReceiver<WriteAck>,
    failure: Arc<Mutex<Option<WriteFailure>>>,
}

impl WriteHandle {
    pub(crate) fn wait(self) -> Result<()> {
        match self.reply.recv() {
            Ok(Ok(())) => Ok(()),
            Ok(Err(failure)) => Err(failure.to_error()),
            Err(_) => Err(current_failure(&self.failure).map_or_else(
                || QsyncError::Internal("single writer stopped".into()),
                |failure| failure.to_error(),
            )),
        }
    }
}

pub(crate) struct QueuedWriter {
    sender: SyncSender<WriteRequest>,
    failure: Arc<Mutex<Option<WriteFailure>>>,
}

impl QueuedWriter {
    pub(crate) fn spawn(file: Arc<File>, parallel: usize) -> Result<(Arc<Self>, JoinHandle<()>)> {
        let (sender, receiver) = mpsc::sync_channel(queue_capacity(parallel));
        let failure = Arc::new(Mutex::new(None));
        let loop_failure = Arc::clone(&failure);
        let join = thread::Builder::new()
            .name("qsync-receiver-writer".into())
            .spawn(move || writer_loop(file, receiver, loop_failure))
            .map_err(|err| QsyncError::Internal(format!("spawn receiver writer: {err}")))?;
        Ok((Arc::new(Self { sender, failure }), join))
    }

    pub(crate) fn submit(&self, offset: u64, data: &[u8]) -> Result<WriteHandle> {
        if let Some(failure) = current_failure(&self.failure) {
            return Err(failure.to_error());
        }
        let (reply_tx, reply_rx) = mpsc::channel();
        let request = WriteRequest {
            offset,
            data: data.to_vec(),
            reply: reply_tx,
        };
        if self.sender.send(request).is_err() {
            return Err(current_failure(&self.failure).map_or_else(
                || QsyncError::Internal("single writer stopped".into()),
                |failure| failure.to_error(),
            ));
        }
        Ok(WriteHandle {
            reply: reply_rx,
            failure: Arc::clone(&self.failure),
        })
    }
}

fn current_failure(failure: &Arc<Mutex<Option<WriteFailure>>>) -> Option<WriteFailure> {
    failure.lock().ok().and_then(|guard| guard.clone())
}

fn writer_loop(
    file: Arc<File>,
    receiver: MpscReceiver<WriteRequest>,
    failure: Arc<Mutex<Option<WriteFailure>>>,
) {
    let mut batch = Vec::with_capacity(MAX_BATCH_REQUESTS);
    let mut coalesce = Vec::with_capacity(MAX_BATCH_BYTES);
    loop {
        let first = match receiver.recv() {
            Ok(request) => request,
            Err(_) => break,
        };
        batch.clear();
        let mut batch_bytes = first.data.len();
        batch.push(first);
        let mut disconnected = false;
        while batch.len() < MAX_BATCH_REQUESTS && batch_bytes < MAX_BATCH_BYTES {
            match receiver.try_recv() {
                Ok(request) => {
                    batch_bytes = batch_bytes.saturating_add(request.data.len());
                    batch.push(request);
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        match write_batch(&file, &mut batch, &mut coalesce) {
            Ok(_) => {
                for request in batch.drain(..) {
                    let _ = request.reply.send(Ok(()));
                }
            }
            Err(err) => {
                let failure_value = WriteFailure::new(&err);
                if let Ok(mut guard) = failure.lock() {
                    if guard.is_none() {
                        *guard = Some(failure_value.clone());
                    }
                }
                for request in batch.drain(..) {
                    let _ = request.reply.send(Err(failure_value.clone()));
                }
                break;
            }
        }
        if disconnected {
            break;
        }
    }
}

/// Write one batch and return the number of `write_all_at` calls made.
fn write_batch(file: &File, batch: &mut [WriteRequest], coalesce: &mut Vec<u8>) -> Result<usize> {
    if batch.is_empty() {
        return Ok(0);
    }
    batch.sort_by_key(|request| request.offset);
    let mut writes = 0usize;
    let mut start = 0usize;
    while start < batch.len() {
        let run_offset = batch[start].offset;
        let mut run_len = batch[start].data.len();
        let mut end = start + 1;
        while end < batch.len() {
            let request = &batch[end];
            let Some(expected_offset) = run_offset.checked_add(run_len as u64) else {
                break;
            };
            let Some(next_len) = run_len.checked_add(request.data.len()) else {
                break;
            };
            if request.offset != expected_offset || next_len > MAX_BATCH_BYTES {
                break;
            }
            run_len = next_len;
            end += 1;
        }
        if end - start == 1 {
            write_all_at(file, &batch[start].data, run_offset)?;
        } else {
            coalesce.clear();
            if coalesce.capacity() < run_len {
                coalesce.reserve(run_len);
            }
            for request in &batch[start..end] {
                coalesce.extend_from_slice(&request.data);
            }
            write_all_at(file, coalesce, run_offset)?;
        }
        writes += 1;
        start = end;
    }
    Ok(writes)
}

#[cfg(test)]
mod tests {
    use std::fs::OpenOptions;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    use super::*;

    fn temp_path(tag: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        std::env::temp_dir().join(format!(
            "qsync-writer-{tag}-{}-{nanos}.bin",
            std::process::id()
        ))
    }

    fn request(offset: u64, data: &[u8]) -> (WriteRequest, MpscReceiver<WriteAck>) {
        let (reply, rx) = mpsc::channel();
        (
            WriteRequest {
                offset,
                data: data.to_vec(),
                reply,
            },
            rx,
        )
    }

    #[test]
    fn batch_coalesces_adjacent_frames_in_offset_order() {
        let path = temp_path("coalesce");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let (r2, _rx2) = request(4, b"efg");
        let (r0, _rx0) = request(0, b"ab");
        let (r1, _rx1) = request(2, b"cd");
        let mut batch = [r2, r0, r1];
        let mut coalesce = Vec::with_capacity(MAX_BATCH_BYTES);

        let writes = write_batch(&file, &mut batch, &mut coalesce).unwrap();

        assert_eq!(writes, 1);
        assert_eq!(std::fs::read(&path).unwrap(), b"abcdefg");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn batch_keeps_non_adjacent_frames_separate() {
        let path = temp_path("gaps");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let (r1, _rx1) = request(4, b"ef");
        let (r0, _rx0) = request(0, b"ab");
        let mut batch = [r1, r0];
        let mut coalesce = Vec::with_capacity(MAX_BATCH_BYTES);

        let writes = write_batch(&file, &mut batch, &mut coalesce).unwrap();

        assert_eq!(writes, 2);
        assert_eq!(std::fs::read(&path).unwrap(), b"ab\0\0ef");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn batch_splits_runs_at_the_byte_cap() {
        let path = temp_path("cap");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let chunk = vec![0x5au8; 1024 * 1024];
        let mut batch = Vec::new();
        let mut receivers = Vec::new();
        for index in 0..5u64 {
            let (request, rx) = request(index * chunk.len() as u64, &chunk);
            batch.push(request);
            receivers.push(rx);
        }
        let mut coalesce = Vec::with_capacity(MAX_BATCH_BYTES);

        let writes = write_batch(&file, &mut batch, &mut coalesce).unwrap();

        assert_eq!(writes, 2);
        assert_eq!(std::fs::metadata(&path).unwrap().len(), 5 * 1024 * 1024);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn writer_propagates_write_error_and_stops() {
        let path = temp_path("error");
        std::fs::write(&path, b"").unwrap();
        let file = OpenOptions::new().read(true).open(&path).unwrap();
        let (writer, join) = QueuedWriter::spawn(Arc::new(file), 2).unwrap();

        let first = writer.submit(0, b"data").unwrap();
        let err = first.wait().unwrap_err();
        assert_eq!(err.exit_code(), ErrorCode::Target.as_u8());
        assert!(writer.submit(0, b"more").is_err());
        drop(writer);
        join.join().unwrap();
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn queue_capacity_scales_with_parallelism() {
        assert_eq!(queue_capacity(0), MAX_INFLIGHT_PER_WORKER);
        assert_eq!(queue_capacity(8), 8 * MAX_INFLIGHT_PER_WORKER);
    }
}
