//! Receiver-side data plane: authentication, frame validation, checkpointing,
//! idempotent duplicate handling and final commit.

use std::fs::{File, OpenOptions};
use std::io::{BufReader, Seek, SeekFrom, Write};
use std::net::TcpListener;
use std::panic::{self, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use super::stream::{CloseHook, DataStream, StreamReader, StreamWriter};
use crate::checkpoint::meta::{
    DecodedMetaFile, JournalEntry, META_VERSION_V1, encode_journal_record, journal_record_len,
};
use crate::checkpoint::{Bitmap, SourceIdentity, TransferMeta};
use crate::checksum::ChunkHasher;
use crate::chunk::{Chunk, ChunkPlan};
use crate::config::{
    CHUNK_SIZE_ALIGNMENT, DEFAULT_READ_BUFFER_SIZE, MAX_CHUNK_SIZE, MAX_PARALLEL, MIN_CHUNK_SIZE,
    MIN_PARALLEL,
};
use crate::error::{ErrorCode, QsyncError, Result};
use crate::fileio::{
    AlignedBuffer, direct_io_unsupported, is_direct_io_aligned, open_direct_write, preallocate,
    write_all_at, write_all_direct_at,
};
use crate::protocol::control::{TOKEN_BYTES, TRANSFER_ID_BYTES, random_transfer_id};
use crate::protocol::frame::{self, FrameReader, FrameType, MAX_FRAME_PAYLOAD};

const FRAME_SIZE: usize = MAX_FRAME_PAYLOAD;
const CHUNK_UNSEEN: u8 = 0;
const CHUNK_IN_PROGRESS: u8 = 1;
const CHUNK_DONE: u8 = 2;
const COMMIT_POLL_INTERVAL: Duration = Duration::from_millis(20);
const IDLE_COMMIT_GRACE: Duration = Duration::from_millis(5);
const META_COMPACTION_MIN_BYTES: usize = 1024 * 1024;

/// Receiver write path selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReceiverWriteMode {
    /// Buffered `pwrite` through the filesystem page cache (default).
    #[default]
    Buffered,
    /// Aligned `O_DIRECT` writes for eligible multi-worker transfers, with
    /// buffered fallback when direct I/O is unavailable or unaligned.
    Direct,
}

#[derive(Debug, Clone)]
pub struct ReceiverOptions {
    pub dest_path: PathBuf,
    pub requested_chunk_size: u32,
    pub file_size: u64,
    pub source: SourceIdentity,
    pub overwrite: bool,
    pub parallel: usize,
    pub write_mode: ReceiverWriteMode,
    pub checkpoint_bytes: u64,
    pub checkpoint_interval: Duration,
    pub accept_timeout: Duration,
    pub idle_timeout: Duration,
    pub token: [u8; TOKEN_BYTES],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReceiverConfig {
    pub transfer_id: [u8; TRANSFER_ID_BYTES],
    pub chunk_size: u32,
    pub bitmap: Bitmap,
}

impl ReceiverConfig {
    pub fn bitmap_hex(&self) -> String {
        hex::encode(self.bitmap.as_bytes())
    }

    pub fn completed_chunks(&self) -> u64 {
        self.bitmap.count_set()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ReceiverStats {
    pub bytes_received: u64,
    pub frames: u64,
    pub duplicate_bytes: u64,
    pub checkpoints: u64,
    pub completed_chunks: u64,
    pub total_chunks: u64,
    pub already_committed: bool,
    pub elapsed: Duration,
    pub sync_elapsed: Duration,
    /// Effective receiver write path for the session. Tail frames and other
    /// unaligned writes can still fall back to buffered I/O while `Direct`
    /// remains effective.
    pub write_mode: ReceiverWriteMode,
}

struct ChunkTable {
    states: Vec<u8>,
    hashes: Vec<[u8; 32]>,
}

struct PendingChunk {
    id: u64,
    hash: [u8; 32],
    owner: usize,
}

struct CommitState {
    meta: TransferMeta,
    pending: Vec<PendingChunk>,
    pending_bytes: u64,
    last_commit: Instant,
    idle_since: Option<Instant>,
    abort: Option<String>,
}

struct MetaJournal {
    file: Option<File>,
    snapshot_len: usize,
    journal_len: usize,
    next_seq: u64,
    compact_threshold: usize,
}

impl MetaJournal {
    fn compact_threshold(snapshot_len: usize) -> usize {
        (snapshot_len / 2).max(META_COMPACTION_MIN_BYTES)
    }

    fn inactive(snapshot_len: usize) -> Self {
        Self {
            file: None,
            snapshot_len,
            journal_len: 0,
            next_seq: 1,
            compact_threshold: Self::compact_threshold(snapshot_len),
        }
    }

    fn open(path: &Path, snapshot_len: usize, journal_len: usize, next_seq: u64) -> Result<Self> {
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .open(path)
            .map_err(|err| target(format!("open meta {}: {err}", path.display())))?;
        Ok(Self {
            file: Some(file),
            snapshot_len,
            journal_len,
            next_seq,
            compact_threshold: Self::compact_threshold(snapshot_len),
        })
    }

    fn close(&mut self) {
        self.file = None;
    }

    fn append(&mut self, entries: &[JournalEntry]) -> Result<()> {
        let record = encode_journal_record(self.next_seq, entries)?;
        let next_seq = self
            .next_seq
            .checked_add(1)
            .ok_or_else(|| internal("meta journal sequence overflow"))?;
        let next_journal_len = self
            .journal_len
            .checked_add(record.len())
            .ok_or_else(|| internal("meta journal length overflow"))?;
        let offset = self
            .snapshot_len
            .checked_add(self.journal_len)
            .ok_or_else(|| internal("meta journal offset overflow"))?;
        let offset = u64::try_from(offset)
            .map_err(|_| internal("meta journal offset does not fit in u64"))?;
        let file = self
            .file
            .as_mut()
            .ok_or_else(|| internal("meta journal is not open"))?;
        file.seek(SeekFrom::Start(offset))
            .map_err(|err| target(format!("seek meta journal: {err}")))?;
        file.write_all(&record)
            .map_err(|err| target(format!("append meta journal: {err}")))?;
        file.sync_all()
            .map_err(|err| target(format!("fsync meta journal: {err}")))?;
        self.journal_len = next_journal_len;
        self.next_seq = next_seq;
        Ok(())
    }

    fn reset_after_compaction(&mut self, path: &Path, snapshot_len: usize) -> Result<()> {
        let new = Self::open(path, snapshot_len, 0, 1)?;
        *self = new;
        Ok(())
    }
}

pub struct Receiver {
    plan: ChunkPlan,
    file: Arc<File>,
    dest_path: PathBuf,
    part_path: PathBuf,
    meta_path: PathBuf,
    meta: TransferMeta,
    journal: Mutex<MetaJournal>,
    state: Arc<ReceiverState>,
    parallel: usize,
    direct: Option<Arc<DirectWriter>>,
    checkpoint_bytes: u64,
    checkpoint_interval: Duration,
    accept_timeout: Duration,
    idle_timeout: Duration,
    token: [u8; TOKEN_BYTES],
    overwrite: bool,
    already_committed: bool,
}

struct ReceiverState {
    plan: ChunkPlan,
    chunks: Mutex<ChunkTable>,
    commit: Mutex<CommitState>,
    commit_cv: Condvar,
    started: OnceLock<Instant>,
    last_activity: Mutex<Instant>,
    done_chunks: AtomicU64,
    finished_workers: AtomicU64,
    active_chunks: AtomicU64,
    bytes: AtomicU64,
    frames: AtomicU64,
    duplicate_bytes: AtomicU64,
    checkpoints: AtomicU64,
}

impl ReceiverState {
    fn new(plan: ChunkPlan, meta: TransferMeta) -> Result<Self> {
        let count = plan.chunk_count() as usize;
        let mut states = vec![CHUNK_UNSEEN; count];
        let mut done_chunks = 0u64;
        for id in 0..plan.chunk_count() {
            if meta.is_chunk_committed(id)? {
                states[id as usize] = CHUNK_DONE;
                done_chunks += 1;
            }
        }
        let hashes = meta.chunk_hashes.clone();
        Ok(Self {
            plan,
            chunks: Mutex::new(ChunkTable { states, hashes }),
            commit: Mutex::new(CommitState {
                meta,
                pending: Vec::new(),
                pending_bytes: 0,
                last_commit: Instant::now(),
                idle_since: None,
                abort: None,
            }),
            commit_cv: Condvar::new(),
            started: OnceLock::new(),
            last_activity: Mutex::new(Instant::now()),
            done_chunks: AtomicU64::new(done_chunks),
            finished_workers: AtomicU64::new(0),
            active_chunks: AtomicU64::new(0),
            bytes: AtomicU64::new(0),
            frames: AtomicU64::new(0),
            duplicate_bytes: AtomicU64::new(0),
            checkpoints: AtomicU64::new(0),
        })
    }

    fn mark_started(&self) {
        self.started.get_or_init(Instant::now);
    }

    fn touch(&self) {
        if let Ok(mut last) = self.last_activity.lock() {
            *last = Instant::now();
        }
    }

    fn idle_elapsed(&self) -> Option<Duration> {
        self.last_activity.lock().ok().map(|last| last.elapsed())
    }

    fn begin_chunk(&self, chunk: Chunk) -> Result<()> {
        let mut table = self
            .chunks
            .lock()
            .map_err(|_| internal("chunk table poisoned"))?;
        let state = table
            .states
            .get_mut(chunk.id as usize)
            .ok_or_else(|| protocol(format!("chunk id {} out of range", chunk.id)))?;
        match *state {
            CHUNK_UNSEEN => {
                *state = CHUNK_IN_PROGRESS;
                Ok(())
            }
            CHUNK_IN_PROGRESS => Err(protocol(format!(
                "chunk {} is already in progress on another connection",
                chunk.id
            ))),
            CHUNK_DONE => Err(protocol(format!(
                "duplicate chunk {} before its commit",
                chunk.id
            ))),
            _ => Err(internal("invalid chunk state")),
        }
    }

    fn finish_chunk(&self, chunk: Chunk, hash: [u8; 32], owner: usize) -> Result<()> {
        {
            let mut table = self
                .chunks
                .lock()
                .map_err(|_| internal("chunk table poisoned"))?;
            let state = table
                .states
                .get_mut(chunk.id as usize)
                .ok_or_else(|| protocol(format!("chunk id {} out of range", chunk.id)))?;
            if *state != CHUNK_IN_PROGRESS {
                return Err(internal(format!(
                    "chunk {} was not marked in progress",
                    chunk.id
                )));
            }
            *state = CHUNK_DONE;
            let slot = table
                .hashes
                .get_mut(chunk.id as usize)
                .ok_or_else(|| internal("chunk hash table is too short"))?;
            *slot = hash;
        }

        {
            let mut commit = self
                .commit
                .lock()
                .map_err(|_| internal("commit state poisoned"))?;
            commit.pending.push(PendingChunk {
                id: chunk.id,
                hash,
                owner,
            });
            commit.pending_bytes = commit.pending_bytes.saturating_add(chunk.length as u64);
        }
        self.done_chunks.fetch_add(1, Ordering::SeqCst);
        self.commit_cv.notify_all();
        Ok(())
    }

    fn mark_chunk_active(&self) {
        self.active_chunks.fetch_add(1, Ordering::SeqCst);
        if let Ok(mut commit) = self.commit.lock() {
            commit.idle_since = None;
        }
    }

    fn mark_chunk_inactive(&self) {
        self.active_chunks.fetch_sub(1, Ordering::SeqCst);
        self.commit_cv.notify_all();
    }

    fn is_committed(&self, chunk_id: u64) -> Result<bool> {
        let commit = self
            .commit
            .lock()
            .map_err(|_| internal("commit state poisoned"))?;
        commit.meta.is_chunk_committed(chunk_id)
    }

    fn abort(&self, reason: String) {
        if let Ok(mut commit) = self.commit.lock() {
            if commit.abort.is_none() {
                commit.abort = Some(reason);
            }
        }
        self.commit_cv.notify_all();
    }

    fn abort_reason(&self) -> Option<String> {
        self.commit
            .lock()
            .ok()
            .and_then(|commit| commit.abort.clone())
    }

    fn meta_snapshot(&self) -> Result<TransferMeta> {
        Ok(self
            .commit
            .lock()
            .map_err(|_| internal("commit state poisoned"))?
            .meta
            .clone())
    }

    fn verify_complete(&self) -> Result<()> {
        let commit = self
            .commit
            .lock()
            .map_err(|_| internal("commit state poisoned"))?;
        if !commit.meta.is_complete() {
            return Err(protocol(format!(
                "bitmap is not complete: {}/{} chunks committed",
                commit.meta.completed_chunks(),
                self.plan.chunk_count()
            )));
        }
        Ok(())
    }

    fn maybe_commit(
        &self,
        file: &File,
        meta_path: &Path,
        journal: &mut MetaJournal,
        checkpoint_bytes: u64,
        checkpoint_interval: Duration,
        force: bool,
    ) -> Result<Vec<PendingChunk>> {
        let pending = {
            let mut commit = self
                .commit
                .lock()
                .map_err(|_| internal("commit state poisoned"))?;
            if commit.pending.is_empty() {
                commit.idle_since = None;
                return Ok(Vec::new());
            }
            let all_done = self.done_chunks.load(Ordering::SeqCst) == self.plan.chunk_count();
            let idle_workers = self.active_chunks.load(Ordering::SeqCst) == 0;
            let idle_due = if idle_workers {
                let since = *commit.idle_since.get_or_insert_with(Instant::now);
                since.elapsed() >= IDLE_COMMIT_GRACE
            } else {
                commit.idle_since = None;
                false
            };
            let due = force
                || all_done
                || idle_due
                || commit.pending_bytes >= checkpoint_bytes
                || commit.last_commit.elapsed() >= checkpoint_interval;
            if !due {
                return Ok(Vec::new());
            }
            commit.pending_bytes = 0;
            commit.idle_since = None;
            std::mem::take(&mut commit.pending)
        };

        file.sync_data()
            .map_err(|err| target(format!("fdatasync .part: {err}")))?;

        let entries: Vec<JournalEntry> = pending
            .iter()
            .map(|chunk| JournalEntry {
                chunk_id: chunk.id,
                hash: chunk.hash,
            })
            .collect();
        let record_len = journal_record_len(entries.len())?;
        let exceeds_threshold = journal
            .journal_len
            .checked_add(record_len)
            .is_none_or(|total| total > journal.compact_threshold);
        if exceeds_threshold {
            let mut new_meta = self.meta_snapshot()?;
            for chunk in &pending {
                new_meta.set_chunk_committed(chunk.id, chunk.hash)?;
            }
            let encoded = new_meta.encode()?;
            let snapshot_len = encoded.len();
            journal.close();
            write_meta_atomic(meta_path, &encoded)?;
            journal.reset_after_compaction(meta_path, snapshot_len)?;
            {
                let mut commit = self
                    .commit
                    .lock()
                    .map_err(|_| internal("commit state poisoned"))?;
                commit.meta = new_meta;
                commit.last_commit = Instant::now();
            }
        } else {
            journal.append(&entries)?;
            {
                let mut commit = self
                    .commit
                    .lock()
                    .map_err(|_| internal("commit state poisoned"))?;
                for chunk in &pending {
                    commit.meta.set_chunk_committed(chunk.id, chunk.hash)?;
                }
                commit.last_commit = Instant::now();
            }
        }
        self.checkpoints.fetch_add(1, Ordering::Relaxed);
        self.commit_cv.notify_all();
        Ok(pending)
    }

    fn stats(
        &self,
        sync_elapsed: Duration,
        already_committed: bool,
        write_mode: ReceiverWriteMode,
    ) -> Result<ReceiverStats> {
        let completed_chunks = self
            .commit
            .lock()
            .map_err(|_| internal("commit state poisoned"))?
            .meta
            .completed_chunks();
        let elapsed = self
            .started
            .get()
            .map(Instant::elapsed)
            .unwrap_or(Duration::ZERO);
        Ok(ReceiverStats {
            bytes_received: self.bytes.load(Ordering::Relaxed),
            frames: self.frames.load(Ordering::Relaxed),
            duplicate_bytes: self.duplicate_bytes.load(Ordering::Relaxed),
            checkpoints: self.checkpoints.load(Ordering::Relaxed),
            completed_chunks,
            total_chunks: self.plan.chunk_count(),
            already_committed,
            elapsed,
            sync_elapsed,
            write_mode,
        })
    }
}

struct DirectWriter {
    file: File,
    disabled: AtomicBool,
}

impl DirectWriter {
    fn open(path: &Path) -> Result<Option<Arc<Self>>> {
        match open_direct_write(path) {
            Ok(file) => Ok(Some(Arc::new(Self {
                file,
                disabled: AtomicBool::new(false),
            }))),
            Err(err) if direct_io_unsupported(&err) => Ok(None),
            Err(err) => Err(target(format!(
                "open direct .part {}: {err}",
                path.display()
            ))),
        }
    }

    fn is_active(&self) -> bool {
        !self.disabled.load(Ordering::Acquire)
    }

    fn disable(&self) {
        self.disabled.store(true, Ordering::Release);
    }

    fn write_aligned(
        &self,
        buffer: &AlignedBuffer,
        len: usize,
        offset: u64,
    ) -> std::io::Result<()> {
        write_all_direct_at(&self.file, &buffer.as_slice()[..len], offset)
    }
}

struct ConnectionAck {
    writer: Mutex<StreamWriter>,
}

impl ConnectionAck {
    fn new(writer: StreamWriter) -> Self {
        Self {
            writer: Mutex::new(writer),
        }
    }

    fn send(&self, frame_type: FrameType, payload: &[u8]) -> Result<()> {
        let mut writer = self
            .writer
            .lock()
            .map_err(|_| internal("connection writer poisoned"))?;
        frame::write_frame(&mut **writer, frame_type, 0, 0, payload).map_err(connection_io)?;
        Ok(())
    }

    fn flush(&self) {
        if let Ok(mut writer) = self.writer.lock() {
            let _ = writer.flush();
        }
    }
}

struct WorkerDone {
    state: Arc<ReceiverState>,
}

impl Drop for WorkerDone {
    fn drop(&mut self) {
        self.state.finished_workers.fetch_add(1, Ordering::SeqCst);
        self.state.commit_cv.notify_all();
    }
}

impl Receiver {
    pub fn prepare(options: ReceiverOptions) -> Result<Self> {
        validate_options(&options)?;

        let dest = options.dest_path.clone();
        let part = append_suffix(&dest, ".qsync.part");
        let meta_path = append_suffix(&dest, ".qsync.meta");
        let meta_tmp = append_suffix(&dest, ".qsync.meta.tmp");
        let paths = ReceiverPaths {
            dest: &dest,
            part: &part,
            meta: &meta_path,
            meta_tmp: &meta_tmp,
        };

        ensure_parent_dir(&dest)?;
        reject_symlink(&dest)?;
        reject_symlink(&part)?;
        reject_symlink(&meta_path)?;
        reject_symlink(&meta_tmp)?;
        if dest.is_dir() {
            return Err(target(format!(
                "destination {} is a directory",
                dest.display()
            )));
        }

        let mut existing: Option<DecodedMetaFile> = None;
        if meta_path.exists() {
            match load_meta_file(&meta_path) {
                Ok(decoded) => {
                    if let Some(problem) = meta_problem(&decoded.meta, &options) {
                        if options.overwrite {
                            clean_residuals(paths)?;
                        } else {
                            return Err(problem);
                        }
                    } else {
                        existing = Some(decoded);
                    }
                }
                Err(err) => {
                    if options.overwrite {
                        clean_residuals(paths)?;
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        if let Some(decoded) = existing {
            let info = LoadedMetaInfo::from_decoded(&decoded);
            let meta = decoded.meta;
            let plan = ChunkPlan::new(meta.file_size, meta.chunk_size)?;
            if part.exists() {
                let part_len = std::fs::metadata(&part)
                    .map_err(|err| target(format!("stat part {}: {err}", part.display())))?
                    .len();
                if part_len != options.file_size {
                    if options.overwrite {
                        clean_residuals(paths)?;
                    } else {
                        return Err(target(format!(
                            "part file size is {part_len}, expected {}; pass --overwrite to reset",
                            options.file_size
                        )));
                    }
                } else {
                    if dest.exists() {
                        // The link/unlink fallback has a small window where a
                        // crash leaves both names pointing at the same inode.
                        // Treat that as a published destination, not a
                        // conflict, and drop the redundant .part name.
                        #[cfg(unix)]
                        if meta.is_complete() && same_file(&part, &dest)? {
                            std::fs::remove_file(&part).map_err(|err| {
                                target(format!("remove duplicate part {}: {err}", part.display()))
                            })?;
                            fsync_parent(&part)?;
                            let file = File::open(&dest).map_err(|err| {
                                target(format!("open destination {}: {err}", dest.display()))
                            })?;
                            let journal = MetaJournal::inactive(meta.snapshot_len()?);
                            return Self::from_prepared(
                                options, plan, meta, file, dest, part, meta_path, true, journal,
                            );
                        }
                        if !options.overwrite {
                            return Err(target(format!(
                                "destination {} exists; pass --overwrite to replace it",
                                dest.display()
                            )));
                        }
                    }
                    let file = OpenOptions::new()
                        .read(true)
                        .write(true)
                        .open(&part)
                        .map_err(|err| target(format!("open part {}: {err}", part.display())))?;
                    let journal = if meta.is_complete() {
                        MetaJournal::inactive(meta.snapshot_len()?)
                    } else {
                        prepare_existing_journal(&meta_path, &meta, info)?
                    };
                    return Self::from_prepared(
                        options, plan, meta, file, dest, part, meta_path, false, journal,
                    );
                }
            } else if meta.is_complete()
                && dest.exists()
                && std::fs::metadata(&dest)
                    .map_err(|err| target(format!("stat destination {}: {err}", dest.display())))?
                    .len()
                    == options.file_size
            {
                let file = File::open(&dest)
                    .map_err(|err| target(format!("open destination {}: {err}", dest.display())))?;
                let journal = MetaJournal::inactive(meta.snapshot_len()?);
                return Self::from_prepared(
                    options, plan, meta, file, dest, part, meta_path, true, journal,
                );
            } else if options.overwrite {
                clean_residuals(paths)?;
            } else {
                return Err(target(
                    "meta exists but .part is missing and the destination is not a complete copy; pass --overwrite to reset",
                ));
            }
        }

        if part.exists() {
            if options.overwrite {
                clean_residuals(paths)?;
            } else {
                return Err(target(format!(
                    "part file {} exists without meta; pass --overwrite to reset",
                    part.display()
                )));
            }
        }
        if dest.exists() && !options.overwrite {
            return Err(target(format!(
                "destination {} exists; pass --overwrite to replace it",
                dest.display()
            )));
        }

        let transfer_id = random_transfer_id()?;
        let plan = ChunkPlan::new(options.file_size, options.requested_chunk_size)?;
        let meta = TransferMeta::new(transfer_id, plan, options.source)?;
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&part)
            .map_err(|err| target(format!("create part {}: {err}", part.display())))?;
        preallocate(&file, options.file_size)?;
        file.sync_all()
            .map_err(|err| target(format!("fsync new .part: {err}")))?;
        fsync_parent(&part)?;
        let encoded = meta.encode()?;
        write_meta_atomic(&meta_path, &encoded)?;
        let journal = MetaJournal::open(&meta_path, encoded.len(), 0, 1)?;

        Self::from_prepared(
            options, plan, meta, file, dest, part, meta_path, false, journal,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn from_prepared(
        options: ReceiverOptions,
        plan: ChunkPlan,
        meta: TransferMeta,
        file: File,
        dest_path: PathBuf,
        part_path: PathBuf,
        meta_path: PathBuf,
        already_committed: bool,
        journal: MetaJournal,
    ) -> Result<Self> {
        let direct = if options.write_mode == ReceiverWriteMode::Direct
            && options.parallel > 1
            && plan.chunk_count() > 1
            && !already_committed
            && !meta.is_complete()
        {
            DirectWriter::open(&part_path)?
        } else {
            None
        };
        let state = Arc::new(ReceiverState::new(plan, meta.clone())?);
        let file = Arc::new(file);
        Ok(Self {
            plan,
            file,
            dest_path,
            part_path,
            meta_path,
            meta,
            journal: Mutex::new(journal),
            state,
            parallel: options.parallel,
            direct,
            checkpoint_bytes: options.checkpoint_bytes,
            checkpoint_interval: options.checkpoint_interval,
            accept_timeout: options.accept_timeout,
            idle_timeout: options.idle_timeout,
            token: options.token,
            overwrite: options.overwrite,
            already_committed,
        })
    }

    fn commit_and_ack(&self, ack_handles: &[Arc<ConnectionAck>], force: bool) -> Result<()> {
        let pending = {
            let mut journal = self
                .journal
                .lock()
                .map_err(|_| internal("meta journal poisoned"))?;
            self.state.maybe_commit(
                &self.file,
                &self.meta_path,
                &mut journal,
                self.checkpoint_bytes,
                self.checkpoint_interval,
                force,
            )?
        };
        send_committed_acks(ack_handles, &pending)
    }

    fn close_journal(&self) -> Result<()> {
        let mut journal = self
            .journal
            .lock()
            .map_err(|_| internal("meta journal poisoned"))?;
        journal.close();
        Ok(())
    }

    pub fn config(&self) -> ReceiverConfig {
        ReceiverConfig {
            transfer_id: self.meta.transfer_id,
            chunk_size: self.meta.chunk_size,
            bitmap: self.meta.bitmap.clone(),
        }
    }

    pub fn is_complete(&self) -> bool {
        self.meta.bitmap.is_complete()
    }

    /// Accept the configured number of data connections and wait for all
    /// chunks. If the resume bitmap is already complete, no connections are
    /// accepted and the caller should go straight to `finish`.
    pub fn run(&self, listener: TcpListener) -> Result<ReceiverStats> {
        self.run_with_cancel(listener, Arc::new(AtomicBool::new(false)))
    }

    /// Like [`run`](Self::run), but stops waiting if `cancel` becomes true.
    /// The server uses this to react to control-channel EOF while accepting.
    pub fn run_with_cancel(
        &self,
        listener: TcpListener,
        cancel: Arc<AtomicBool>,
    ) -> Result<ReceiverStats> {
        if self.meta.bitmap.is_complete() {
            return self.state.stats(
                Duration::ZERO,
                self.already_committed,
                self.effective_write_mode(),
            );
        }

        listener.set_nonblocking(true).map_err(|err| {
            QsyncError::DataConnection(format!("set data listener nonblocking: {err}"))
        })?;
        let mut streams = Vec::with_capacity(self.parallel);
        let accept_started = Instant::now();
        while streams.len() < self.parallel {
            if cancel.load(Ordering::Relaxed) {
                return Err(QsyncError::DataConnection("transfer cancelled".into()));
            }
            match listener.accept() {
                Ok((stream, _)) => {
                    stream.set_nonblocking(false).ok();
                    streams.push(DataStream::from_tcp(stream)?);
                }
                Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                    if accept_started.elapsed() >= self.accept_timeout {
                        return Err(QsyncError::DataConnection(format!(
                            "timed out after {:?} waiting for {} data connections",
                            self.accept_timeout, self.parallel
                        )));
                    }
                    thread::sleep(Duration::from_millis(10));
                }
                Err(err) => {
                    return Err(QsyncError::DataConnection(format!(
                        "accept data connection: {err}"
                    )));
                }
            }
        }
        self.run_streams_with_cancel(streams, cancel)
    }

    /// Run the receiver over already-established blocking streams.
    pub fn run_streams(&self, streams: Vec<DataStream>) -> Result<ReceiverStats> {
        self.run_streams_with_cancel(streams, Arc::new(AtomicBool::new(false)))
    }

    /// Like [`run_streams`](Self::run_streams), but stops waiting if `cancel`
    /// becomes true.
    pub fn run_streams_with_cancel(
        &self,
        streams: Vec<DataStream>,
        cancel: Arc<AtomicBool>,
    ) -> Result<ReceiverStats> {
        if self.meta.bitmap.is_complete() {
            for stream in &streams {
                stream.shutdown();
            }
            return self.state.stats(
                Duration::ZERO,
                self.already_committed,
                self.effective_write_mode(),
            );
        }
        if streams.len() != self.parallel {
            return Err(QsyncError::DataConnection(format!(
                "got {} data streams, expected {}",
                streams.len(),
                self.parallel
            )));
        }

        let cancel_streams: Vec<_> = streams.iter().map(DataStream::shutdown_handle).collect();
        let mut handles = Vec::with_capacity(self.parallel);
        let mut ack_handles = Vec::with_capacity(self.parallel);
        for (owner, stream) in streams.into_iter().enumerate() {
            let (reader, writer, finish) = stream.into_parts();
            let ack = Arc::new(ConnectionAck::new(writer));
            ack_handles.push(Arc::clone(&ack));
            let file = Arc::clone(&self.file);
            let direct = self.direct.as_ref().map(Arc::clone);
            let state = Arc::clone(&self.state);
            let token = self.token;
            let transfer_id = self.meta.transfer_id;
            handles.push(thread::spawn(move || {
                let _done = WorkerDone {
                    state: Arc::clone(&state),
                };
                match panic::catch_unwind(AssertUnwindSafe(|| {
                    handle_connection(
                        reader,
                        finish,
                        ack,
                        file,
                        direct,
                        Arc::clone(&state),
                        transfer_id,
                        token,
                        owner,
                    )
                })) {
                    Ok(Ok(())) => Ok(()),
                    Ok(Err(err)) => {
                        state.abort(format!("{err}"));
                        Err(err)
                    }
                    Err(_) => {
                        let message = "receiver worker panicked".to_string();
                        state.abort(message.clone());
                        Err(QsyncError::Internal(message))
                    }
                }
            }));
        }

        self.state.touch();
        let mut main_error: Option<QsyncError> = None;
        let mut streams_shutdown = false;
        loop {
            if main_error.is_none() && cancel.load(Ordering::Relaxed) {
                let err = QsyncError::DataConnection("transfer cancelled".into());
                self.state.abort(format!("{err}"));
                main_error = Some(err);
            }
            if main_error.is_none() {
                if let Some(reason) = self.state.abort_reason() {
                    main_error = Some(QsyncError::DataConnection(reason));
                }
            }
            if main_error.is_none() && !self.idle_timeout.is_zero() {
                if let Some(idle) = self.state.idle_elapsed() {
                    if idle >= self.idle_timeout {
                        let err = QsyncError::DataConnection(format!(
                            "transfer idle for {idle:?}, timeout is {:?}",
                            self.idle_timeout
                        ));
                        self.state.abort(format!("{err}"));
                        main_error = Some(err);
                    }
                }
            }
            if main_error.is_some() && !streams_shutdown {
                shutdown_streams(&cancel_streams);
                streams_shutdown = true;
            }
            if main_error.is_none() {
                if let Err(err) = self.commit_and_ack(&ack_handles, false) {
                    self.state.abort(format!("{err}"));
                    main_error = Some(err);
                }
            }

            if self.state.finished_workers.load(Ordering::SeqCst) >= self.parallel as u64 {
                break;
            }

            let commit = self
                .state
                .commit
                .lock()
                .map_err(|_| internal("commit state poisoned"))?;
            if self.state.finished_workers.load(Ordering::SeqCst) < self.parallel as u64 {
                let wait = if self.state.active_chunks.load(Ordering::SeqCst) == 0
                    && !commit.pending.is_empty()
                {
                    match commit.idle_since {
                        Some(since) => IDLE_COMMIT_GRACE
                            .saturating_sub(since.elapsed())
                            .min(COMMIT_POLL_INTERVAL),
                        None => COMMIT_POLL_INTERVAL,
                    }
                } else {
                    COMMIT_POLL_INTERVAL
                };
                let _ = self
                    .state
                    .commit_cv
                    .wait_timeout(commit, wait)
                    .map_err(|_| internal("commit state poisoned"))?;
            }
        }

        for handle in handles {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(err)) => {
                    if main_error.is_none() {
                        main_error = Some(err);
                    }
                }
                Err(_) => {
                    if main_error.is_none() {
                        main_error = Some(QsyncError::Internal("receiver worker panicked".into()));
                    }
                }
            }
        }

        if main_error.is_none() {
            if let Some(reason) = self.state.abort_reason() {
                main_error = Some(QsyncError::DataConnection(reason));
            }
        }
        if main_error.is_none() {
            if let Err(err) = self.commit_and_ack(&ack_handles, true) {
                self.state.abort(format!("{err}"));
                main_error = Some(err);
            }
        }
        if let Some(err) = main_error {
            return Err(err);
        }

        self.state.stats(
            Duration::ZERO,
            self.already_committed,
            self.effective_write_mode(),
        )
    }

    /// Verify the bitmap and atomically publish the destination.
    pub fn finish(&self) -> Result<ReceiverStats> {
        self.state.verify_complete()?;
        self.close_journal()?;
        let sync_started = Instant::now();

        if self.already_committed {
            std::fs::remove_file(&self.meta_path).map_err(|err| {
                target(format!("remove meta {}: {err}", self.meta_path.display()))
            })?;
            fsync_parent(&self.meta_path)?;
        } else {
            self.file
                .sync_all()
                .map_err(|err| target(format!("final fsync of .part: {err}")))?;
            if self.dest_path.exists() && !self.overwrite {
                return Err(target(format!(
                    "destination {} exists; pass --overwrite",
                    self.dest_path.display()
                )));
            }
            if self.overwrite {
                std::fs::rename(&self.part_path, &self.dest_path).map_err(|err| {
                    target(format!(
                        "rename {} -> {}: {err}",
                        self.part_path.display(),
                        self.dest_path.display()
                    ))
                })?;
            } else {
                rename_noreplace(&self.part_path, &self.dest_path)?;
            }
            fsync_parent(&self.dest_path)?;

            std::fs::remove_file(&self.meta_path).map_err(|err| {
                target(format!("remove meta {}: {err}", self.meta_path.display()))
            })?;
            fsync_parent(&self.meta_path)?;
        }

        self.state.stats(
            sync_started.elapsed(),
            self.already_committed,
            self.effective_write_mode(),
        )
    }

    pub fn stats(&self) -> Result<ReceiverStats> {
        self.state.stats(
            Duration::ZERO,
            self.already_committed,
            self.effective_write_mode(),
        )
    }

    fn effective_write_mode(&self) -> ReceiverWriteMode {
        match &self.direct {
            Some(direct) if direct.is_active() => ReceiverWriteMode::Direct,
            _ => ReceiverWriteMode::Buffered,
        }
    }

    pub fn dest_path(&self) -> &Path {
        &self.dest_path
    }

    pub fn plan(&self) -> ChunkPlan {
        self.plan
    }
}

#[allow(clippy::too_many_arguments)]
fn handle_connection(
    reader: StreamReader,
    finish: CloseHook,
    ack: Arc<ConnectionAck>,
    file: Arc<File>,
    direct: Option<Arc<DirectWriter>>,
    state: Arc<ReceiverState>,
    transfer_id: [u8; TRANSFER_ID_BYTES],
    token: [u8; TOKEN_BYTES],
    owner: usize,
) -> Result<()> {
    let mut reader = FrameReader::new(BufReader::with_capacity(DEFAULT_READ_BUFFER_SIZE, reader));

    let auth = reader
        .next_frame()
        .map_err(connection_io)?
        .ok_or_else(|| QsyncError::DataConnection("connection closed before AUTH".into()))?;
    if auth.header.frame_type != FrameType::Auth {
        send_error(&ack, ErrorCode::Connection, "expected AUTH frame");
        return Err(QsyncError::DataConnection(
            "expected AUTH frame before data".into(),
        ));
    }
    if auth.header.chunk_id != 0 || auth.header.offset != 0 {
        send_error(&ack, ErrorCode::Protocol, "AUTH header must be zeroed");
        return Err(protocol("AUTH must use chunk_id=0 and offset=0"));
    }
    let auth_ok = auth.payload.len() == TRANSFER_ID_BYTES + TOKEN_BYTES
        && auth.payload[..TRANSFER_ID_BYTES] == transfer_id
        && auth.payload[TRANSFER_ID_BYTES..] == token;
    if !auth_ok {
        send_error(&ack, ErrorCode::Connection, "authentication failed");
        return Err(QsyncError::DataConnection("authentication failed".into()));
    }
    ack.send(FrameType::AuthOk, &[])?;
    state.touch();

    let mut direct_buffer = direct
        .as_ref()
        .map(|_| AlignedBuffer::new(FRAME_SIZE))
        .transpose()?;
    let mut current: Option<ActiveChunk> = None;
    while let Some(frame) = reader.next_frame().map_err(connection_io)? {
        state.touch();
        if frame.header.frame_type != FrameType::ChunkData
            && (frame.header.chunk_id != 0 || frame.header.offset != 0)
        {
            return Err(protocol(format!(
                "non-data frame {:?} must use chunk_id=0 and offset=0",
                frame.header.frame_type
            )));
        }
        match frame.header.frame_type {
            FrameType::ChunkData => {}
            FrameType::Error => {
                let (code, message) = frame::decode_error(frame.payload)?;
                return Err(QsyncError::DataConnection(format!(
                    "client error {code}: {message}"
                )));
            }
            other => {
                return Err(protocol(format!(
                    "unexpected frame type {other:?} on receive path"
                )));
            }
        }

        let chunk = state
            .plan
            .chunk(frame.header.chunk_id)
            .ok_or_else(|| protocol(format!("chunk id {} out of range", frame.header.chunk_id)))?;

        match current.as_ref() {
            Some(active) if active.chunk().id != chunk.id => {
                return Err(protocol(format!(
                    "chunk {} ended early at offset {}; chunk {} arrived",
                    active.chunk().id,
                    active.next_offset(),
                    chunk.id
                )));
            }
            Some(_) => {}
            None => {
                if frame.header.offset != chunk.offset {
                    return Err(protocol(format!(
                        "chunk {} starts at offset {}, expected {}",
                        chunk.id, frame.header.offset, chunk.offset
                    )));
                }
                if state.is_committed(chunk.id)? {
                    state.mark_chunk_active();
                    current = Some(ActiveChunk::Discard(DiscardChunk {
                        chunk,
                        next_offset: chunk.offset,
                    }));
                } else {
                    state.begin_chunk(chunk)?;
                    state.mark_chunk_active();
                    current = Some(ActiveChunk::Write(OpenChunk {
                        chunk,
                        next_offset: chunk.offset,
                        hasher: ChunkHasher::new(),
                    }));
                }
            }
        }

        let active = current
            .as_mut()
            .ok_or_else(|| internal("current chunk missing"))?;
        if frame.header.offset != active.next_offset() {
            return Err(protocol(format!(
                "chunk {} frame offset {} != expected {}",
                chunk.id,
                frame.header.offset,
                active.next_offset()
            )));
        }
        let chunk_end = chunk.offset + chunk.length as u64;
        let expected_len = (chunk_end - active.next_offset()).min(FRAME_SIZE as u64) as usize;
        if frame.payload.len() != expected_len {
            return Err(protocol(format!(
                "chunk {} frame length {} != expected {}",
                chunk.id,
                frame.payload.len(),
                expected_len
            )));
        }

        match current
            .as_mut()
            .ok_or_else(|| internal("current chunk missing"))?
        {
            ActiveChunk::Write(open) => {
                if let Some(direct) = direct.as_deref() {
                    let buffer = direct_buffer
                        .as_mut()
                        .ok_or_else(|| internal("direct write buffer missing"))?;
                    write_frame_direct(&file, direct, buffer, open.next_offset, frame.payload)?;
                } else {
                    write_all_at(&file, frame.payload, open.next_offset)?;
                }
                open.hasher.update_frame(&frame.header.checksum);
                open.next_offset += frame.payload.len() as u64;
                state
                    .bytes
                    .fetch_add(frame.payload.len() as u64, Ordering::Relaxed);
                state.mark_started();
            }
            ActiveChunk::Discard(open) => {
                state
                    .duplicate_bytes
                    .fetch_add(frame.payload.len() as u64, Ordering::Relaxed);
                open.next_offset += frame.payload.len() as u64;
            }
        }
        state.frames.fetch_add(1, Ordering::Relaxed);

        let completed = match current
            .as_ref()
            .ok_or_else(|| internal("current chunk missing"))?
        {
            ActiveChunk::Write(open) => open.next_offset == chunk_end,
            ActiveChunk::Discard(open) => open.next_offset == chunk_end,
        };
        if completed {
            let active = current
                .take()
                .ok_or_else(|| internal("completed chunk missing"))?;
            match active {
                ActiveChunk::Write(open) => {
                    let hash = open.hasher.finalize();
                    state.mark_chunk_inactive();
                    state.finish_chunk(open.chunk, hash, owner)?;
                }
                ActiveChunk::Discard(open) => {
                    state.mark_chunk_inactive();
                    let payload = frame::encode_ack_commit(&[open.chunk.id])?;
                    ack.send(FrameType::AckCommit, &payload)?;
                }
            }
        }
    }

    if let Some(active) = current {
        return Err(protocol(format!(
            "chunk {} incomplete at offset {}, expected end {}",
            active.chunk().id,
            active.next_offset(),
            active.chunk().offset + active.chunk().length as u64
        )));
    }
    ack.flush();
    finish();
    Ok(())
}

fn write_frame_direct(
    buffered_file: &File,
    direct: &DirectWriter,
    buffer: &mut AlignedBuffer,
    offset: u64,
    payload: &[u8],
) -> Result<()> {
    if !direct.is_active() || !is_direct_io_aligned(offset, payload.len()) {
        write_all_at(buffered_file, payload, offset)?;
        return Ok(());
    }
    if payload.len() > buffer.len() {
        return Err(internal("frame payload exceeds direct I/O buffer"));
    }
    buffer.as_mut_slice()[..payload.len()].copy_from_slice(payload);
    match direct.write_aligned(buffer, payload.len(), offset) {
        Ok(()) => Ok(()),
        Err(err) if direct_io_unsupported(&err) => {
            direct.disable();
            write_all_at(buffered_file, payload, offset)?;
            Ok(())
        }
        Err(err) => Err(err.into()),
    }
}

struct OpenChunk {
    chunk: Chunk,
    next_offset: u64,
    hasher: ChunkHasher,
}

struct DiscardChunk {
    chunk: Chunk,
    next_offset: u64,
}

#[allow(clippy::large_enum_variant)]
enum ActiveChunk {
    Write(OpenChunk),
    Discard(DiscardChunk),
}

impl ActiveChunk {
    fn chunk(&self) -> Chunk {
        match self {
            Self::Write(open) => open.chunk,
            Self::Discard(open) => open.chunk,
        }
    }

    fn next_offset(&self) -> u64 {
        match self {
            Self::Write(open) => open.next_offset,
            Self::Discard(open) => open.next_offset,
        }
    }
}

fn send_error(ack: &ConnectionAck, code: ErrorCode, message: &str) {
    if let Ok(payload) = frame::encode_error(code.as_u32(), message) {
        let _ = ack.send(FrameType::Error, &payload);
        ack.flush();
    }
}

fn send_committed_acks(ack_handles: &[Arc<ConnectionAck>], pending: &[PendingChunk]) -> Result<()> {
    for chunk in pending {
        let ack = ack_handles.get(chunk.owner).ok_or_else(|| {
            internal(format!(
                "chunk {} owner {} is out of range",
                chunk.id, chunk.owner
            ))
        })?;
        let payload = frame::encode_ack_commit(&[chunk.id])?;
        ack.send(FrameType::AckCommit, &payload)?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct ReceiverPaths<'a> {
    dest: &'a Path,
    part: &'a Path,
    meta: &'a Path,
    meta_tmp: &'a Path,
}

fn validate_options(options: &ReceiverOptions) -> Result<()> {
    if options.source.size != options.file_size {
        return Err(QsyncError::Config(
            "source size does not match file size".into(),
        ));
    }
    if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&options.requested_chunk_size)
        || options.requested_chunk_size % CHUNK_SIZE_ALIGNMENT != 0
    {
        return Err(QsyncError::Config(format!(
            "chunk size must be {MIN_CHUNK_SIZE}..={MAX_CHUNK_SIZE} and {CHUNK_SIZE_ALIGNMENT}-byte aligned"
        )));
    }
    if !(MIN_PARALLEL..=MAX_PARALLEL).contains(&options.parallel) {
        return Err(QsyncError::Config(format!(
            "parallel must be {MIN_PARALLEL}..={MAX_PARALLEL}"
        )));
    }
    if options.checkpoint_bytes == 0 {
        return Err(QsyncError::Config(
            "checkpoint_bytes must be greater than zero".into(),
        ));
    }
    Ok(())
}

fn meta_problem(meta: &TransferMeta, options: &ReceiverOptions) -> Option<QsyncError> {
    if meta.file_size != options.file_size {
        return Some(target(format!(
            "meta file_size is {}, expected {}",
            meta.file_size, options.file_size
        )));
    }
    if !(MIN_CHUNK_SIZE..=MAX_CHUNK_SIZE).contains(&meta.chunk_size)
        || meta.chunk_size % CHUNK_SIZE_ALIGNMENT != 0
    {
        return Some(target(format!(
            "meta chunk_size {} is invalid",
            meta.chunk_size
        )));
    }
    let plan = match ChunkPlan::new(meta.file_size, meta.chunk_size) {
        Ok(plan) => plan,
        Err(err) => {
            return Some(target(format!("meta chunk geometry is invalid: {err}")));
        }
    };
    if meta.chunk_count != plan.chunk_count() {
        return Some(target(format!(
            "meta chunk_count is {}, expected {}",
            meta.chunk_count,
            plan.chunk_count()
        )));
    }
    if meta.source != options.source {
        return Some(QsyncError::SourceChanged);
    }
    None
}

#[derive(Clone, Copy)]
struct LoadedMetaInfo {
    version: u32,
    snapshot_len: usize,
    journal_len: usize,
    next_seq: u64,
    valid_end: usize,
    truncated_tail: bool,
}

impl LoadedMetaInfo {
    fn from_decoded(decoded: &DecodedMetaFile) -> Self {
        Self {
            version: decoded.version,
            snapshot_len: decoded.snapshot_len,
            journal_len: decoded.journal_len,
            next_seq: decoded.next_seq,
            valid_end: decoded.valid_end,
            truncated_tail: decoded.truncated_tail,
        }
    }
}

fn load_meta_file(path: &Path) -> Result<DecodedMetaFile> {
    let bytes = std::fs::read(path)
        .map_err(|err| target(format!("read meta {}: {err}", path.display())))?;
    TransferMeta::decode_file(&bytes)
}

fn prepare_existing_journal(
    meta_path: &Path,
    meta: &TransferMeta,
    info: LoadedMetaInfo,
) -> Result<MetaJournal> {
    if info.version == META_VERSION_V1 {
        let encoded = meta.encode()?;
        write_meta_atomic(meta_path, &encoded)?;
        return MetaJournal::open(meta_path, encoded.len(), 0, 1);
    }
    if info.truncated_tail {
        truncate_meta_tail(meta_path, info.valid_end)?;
    }
    MetaJournal::open(
        meta_path,
        info.snapshot_len,
        info.journal_len,
        info.next_seq,
    )
}

fn truncate_meta_tail(path: &Path, valid_end: usize) -> Result<()> {
    let len = u64::try_from(valid_end)
        .map_err(|_| target("meta truncation length does not fit in u64"))?;
    let file = OpenOptions::new().write(true).open(path).map_err(|err| {
        target(format!(
            "open meta {} for truncation: {err}",
            path.display()
        ))
    })?;
    file.set_len(len).map_err(|err| {
        target(format!(
            "truncate meta {} to {len} bytes: {err}",
            path.display()
        ))
    })?;
    file.sync_all()
        .map_err(|err| target(format!("fsync truncated meta {}: {err}", path.display())))?;
    Ok(())
}

#[cfg(target_os = "linux")]
fn rename_noreplace(from: &Path, to: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from_c =
        CString::new(from.as_os_str().as_bytes()).map_err(|_| target("part path contains NUL"))?;
    let to_c = CString::new(to.as_os_str().as_bytes())
        .map_err(|_| target("destination path contains NUL"))?;
    // SAFETY: both pointers are valid NUL-terminated strings for the duration
    // of the call, and the directories are referenced by AT_FDCWD. Use the
    // syscall directly because older glibc/musl builds do not export the
    // renameat2 wrapper.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from_c.as_ptr(),
            libc::AT_FDCWD,
            to_c.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    if result == 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    match err.raw_os_error() {
        Some(libc::EEXIST) => Err(target(format!(
            "destination {} exists; pass --overwrite",
            to.display()
        ))),
        // Some filesystems (for example NFSv3) reject RENAME_NOREPLACE with
        // EINVAL or EOPNOTSUPP even though renameat2 exists; use the
        // hard-link fallback there too.
        Some(libc::ENOSYS) | Some(libc::EINVAL) | Some(libc::EOPNOTSUPP) => {
            link_noreplace(from, to)
        }
        _ => Err(target(format!(
            "rename {} -> {}: {err}",
            from.display(),
            to.display()
        ))),
    }
}

/// Fallback for kernels without `renameat2(RENAME_NOREPLACE)`.
///
/// `hard_link` is atomic and refuses an existing destination; removing the
/// source name completes the rename. `.part` and the destination are always in
/// the same directory, so the hard link stays on one filesystem. The caller
/// fsyncs the parent directory after this returns.
#[cfg(target_os = "linux")]
fn link_noreplace(from: &Path, to: &Path) -> Result<()> {
    match std::fs::hard_link(from, to) {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => {
            return Err(target(format!(
                "destination {} exists; pass --overwrite",
                to.display()
            )));
        }
        Err(err) => {
            return Err(target(format!(
                "link {} -> {}: {err}",
                from.display(),
                to.display()
            )));
        }
    }
    std::fs::remove_file(from).map_err(|err| {
        target(format!(
            "remove {} after link to {}: {err}",
            from.display(),
            to.display()
        ))
    })
}

#[cfg(not(target_os = "linux"))]
fn rename_noreplace(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        return Err(target(format!(
            "destination {} exists; pass --overwrite",
            to.display()
        )));
    }
    std::fs::rename(from, to).map_err(|err| {
        target(format!(
            "rename {} -> {}: {err}",
            from.display(),
            to.display()
        ))
    })
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = path.as_os_str().to_os_string();
    value.push(suffix);
    PathBuf::from(value)
}

fn ensure_parent_dir(path: &Path) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    if !parent.is_dir() {
        return Err(target(format!(
            "parent directory {} does not exist",
            parent.display()
        )));
    }
    Ok(())
}

fn reject_symlink(path: &Path) -> Result<()> {
    match std::fs::symlink_metadata(path) {
        Ok(metadata) if metadata.file_type().is_symlink() => {
            Err(target(format!("refusing symlink {}", path.display())))
        }
        Ok(_) => Ok(()),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(target(format!("stat {}: {err}", path.display()))),
    }
}

#[cfg(unix)]
fn same_file(a: &Path, b: &Path) -> Result<bool> {
    use std::os::unix::fs::MetadataExt;

    let a = std::fs::symlink_metadata(a)
        .map_err(|err| target(format!("stat {}: {err}", a.display())))?;
    let b = std::fs::symlink_metadata(b)
        .map_err(|err| target(format!("stat {}: {err}", b.display())))?;
    Ok(a.file_type().is_file()
        && b.file_type().is_file()
        && a.dev() == b.dev()
        && a.ino() == b.ino())
}

fn fsync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let parent = if parent.as_os_str().is_empty() {
        Path::new(".")
    } else {
        parent
    };
    let dir = File::open(parent)
        .map_err(|err| target(format!("open directory {}: {err}", parent.display())))?;
    dir.sync_all()
        .map_err(|err| target(format!("fsync directory {}: {err}", parent.display())))
}

fn write_meta_atomic(meta_path: &Path, bytes: &[u8]) -> Result<()> {
    let tmp = append_suffix(meta_path, ".tmp");
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .open(&tmp)
        .map_err(|err| target(format!("create {}: {err}", tmp.display())))?;
    file.write_all(bytes)
        .map_err(|err| target(format!("write {}: {err}", tmp.display())))?;
    file.sync_all()
        .map_err(|err| target(format!("fsync {}: {err}", tmp.display())))?;
    drop(file);
    std::fs::rename(&tmp, meta_path).map_err(|err| {
        target(format!(
            "rename {} -> {}: {err}",
            tmp.display(),
            meta_path.display()
        ))
    })?;
    fsync_parent(meta_path)
}

fn clean_residuals(paths: ReceiverPaths<'_>) -> Result<()> {
    for path in [paths.part, paths.meta, paths.meta_tmp] {
        match std::fs::remove_file(path) {
            Ok(()) => {}
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => {
                return Err(target(format!("remove {}: {err}", path.display())));
            }
        }
    }
    fsync_parent(paths.dest)
}

fn shutdown_streams(streams: &[CloseHook]) {
    for shutdown in streams {
        shutdown();
    }
}

fn connection_io(err: QsyncError) -> QsyncError {
    match err {
        QsyncError::Io(err) => QsyncError::DataConnection(format!("data connection: {err}")),
        other => other,
    }
}

fn protocol(message: impl Into<String>) -> QsyncError {
    QsyncError::Protocol(message.into())
}

fn target(message: impl Into<String>) -> QsyncError {
    QsyncError::Target(message.into())
}

fn internal(message: impl Into<String>) -> QsyncError {
    QsyncError::Internal(message.into())
}

#[cfg(test)]
mod meta_journal_tests {
    use super::*;
    use crate::checkpoint::meta::META_VERSION_V2;
    use std::fs;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "qsync-meta-journal-test-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    fn options_for(
        dest_path: &Path,
        file_size: u64,
        chunk_size: u32,
        source: SourceIdentity,
    ) -> ReceiverOptions {
        ReceiverOptions {
            dest_path: dest_path.to_path_buf(),
            requested_chunk_size: chunk_size,
            file_size,
            source,
            overwrite: false,
            parallel: 2,
            write_mode: ReceiverWriteMode::Buffered,
            checkpoint_bytes: 1024 * 1024 * 1024,
            checkpoint_interval: Duration::from_secs(3600),
            accept_timeout: Duration::from_secs(1),
            idle_timeout: Duration::from_secs(30),
            token: [0x11; 32],
        }
    }

    fn create_source(path: &Path, size: u64) -> SourceIdentity {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(path)
            .unwrap();
        file.set_len(size).unwrap();
        drop(file);
        let metadata = fs::metadata(path).unwrap();
        SourceIdentity::from_metadata(&metadata).unwrap()
    }

    fn setup() -> (Receiver, PathBuf) {
        let dir = temp_dir();
        let size = 8 * 1024 * 1024u64;
        let chunk_size = 4 * 1024 * 1024u32;
        let source = create_source(&dir.join("source.bin"), size);
        let dest = dir.join("dest.bin");
        let receiver = Receiver::prepare(options_for(&dest, size, chunk_size, source)).unwrap();
        (receiver, dir)
    }

    fn add_pending(receiver: &Receiver, chunk_id: u64, hash: [u8; 32]) {
        let chunk = receiver.plan.chunk(chunk_id).unwrap();
        receiver.state.begin_chunk(chunk).unwrap();
        receiver.state.finish_chunk(chunk, hash, 0).unwrap();
    }

    fn commit_pending(receiver: &Receiver, force: bool) -> Vec<PendingChunk> {
        let mut journal = receiver.journal.lock().unwrap();
        receiver
            .state
            .maybe_commit(
                receiver.file.as_ref(),
                &receiver.meta_path,
                &mut journal,
                receiver.checkpoint_bytes,
                receiver.checkpoint_interval,
                force,
            )
            .unwrap()
    }

    #[test]
    fn new_transfer_writes_v2_snapshot_and_incremental_records() {
        let (receiver, dir) = setup();
        let meta_path = receiver.meta_path.clone();
        let snapshot_len = receiver.meta.snapshot_len().unwrap();
        let initial = fs::read(&meta_path).unwrap();
        assert_eq!(initial.len(), snapshot_len);
        let decoded = TransferMeta::decode_file(&initial).unwrap();
        assert_eq!(decoded.version, META_VERSION_V2);
        assert_eq!(decoded.journal_len, 0);

        add_pending(&receiver, 0, [0xA1; 32]);
        assert_eq!(commit_pending(&receiver, true).len(), 1);
        let after_first = fs::read(&meta_path).unwrap();
        assert_eq!(after_first.len(), snapshot_len + 104);
        let decoded = TransferMeta::decode_file(&after_first).unwrap();
        assert_eq!(decoded.journal_len, 104);
        assert_eq!(decoded.next_seq, 2);
        assert!(decoded.meta.is_chunk_committed(0).unwrap());
        assert!(!decoded.meta.is_chunk_committed(1).unwrap());

        add_pending(&receiver, 1, [0xA2; 32]);
        assert_eq!(commit_pending(&receiver, true).len(), 1);
        let after_second = fs::read(&meta_path).unwrap();
        assert_eq!(after_second.len(), snapshot_len + 208);
        let decoded = TransferMeta::decode_file(&after_second).unwrap();
        assert_eq!(decoded.journal_len, 208);
        assert_eq!(decoded.next_seq, 3);
        assert_eq!(decoded.meta.completed_chunks(), 2);
        assert_eq!(decoded.meta.chunk_hashes[1], [0xA2; 32]);
        assert!(!dir.join("dest.bin.qsync.meta.tmp").exists());

        drop(receiver);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn journal_compaction_rewrites_snapshot_and_resets_sequence() {
        let (receiver, dir) = setup();
        let meta_path = receiver.meta_path.clone();
        let snapshot_len = receiver.meta.snapshot_len().unwrap();
        {
            let mut journal = receiver.journal.lock().unwrap();
            journal.journal_len = journal.compact_threshold;
        }

        add_pending(&receiver, 0, [0xB1; 32]);
        assert_eq!(commit_pending(&receiver, true).len(), 1);
        let compacted = fs::read(&meta_path).unwrap();
        assert_eq!(compacted.len(), snapshot_len);
        let decoded = TransferMeta::decode_file(&compacted).unwrap();
        assert_eq!(decoded.version, META_VERSION_V2);
        assert_eq!(decoded.journal_len, 0);
        assert_eq!(decoded.next_seq, 1);
        assert!(decoded.meta.is_chunk_committed(0).unwrap());
        {
            let journal = receiver.journal.lock().unwrap();
            assert_eq!(journal.journal_len, 0);
            assert_eq!(journal.next_seq, 1);
            assert!(journal.file.is_some());
        }

        add_pending(&receiver, 1, [0xB2; 32]);
        assert_eq!(commit_pending(&receiver, true).len(), 1);
        let appended = fs::read(&meta_path).unwrap();
        assert_eq!(appended.len(), snapshot_len + 104);
        let decoded = TransferMeta::decode_file(&appended).unwrap();
        assert_eq!(decoded.journal_len, 104);
        assert_eq!(decoded.next_seq, 2);
        assert_eq!(decoded.meta.completed_chunks(), 2);

        drop(receiver);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepare_migrates_v1_meta_to_v2_and_preserves_progress() {
        let dir = temp_dir();
        let size = 8 * 1024 * 1024u64;
        let chunk_size = 4 * 1024 * 1024u32;
        let source = create_source(&dir.join("source.bin"), size);
        let dest = dir.join("dest.bin");
        let part_path = dir.join("dest.bin.qsync.part");
        let meta_path = dir.join("dest.bin.qsync.meta");

        let plan = ChunkPlan::new(size, chunk_size).unwrap();
        let mut meta = TransferMeta::new([0x66; 16], plan, source).unwrap();
        meta.set_chunk_committed(0, [0x33; 32]).unwrap();
        fs::write(&meta_path, meta.encode_v1().unwrap()).unwrap();
        let part = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .unwrap();
        part.set_len(size).unwrap();
        drop(part);

        let receiver = Receiver::prepare(options_for(&dest, size, chunk_size, source)).unwrap();
        let migrated = fs::read(&meta_path).unwrap();
        let decoded = TransferMeta::decode_file(&migrated).unwrap();
        assert_eq!(decoded.version, META_VERSION_V2);
        assert_eq!(decoded.journal_len, 0);
        assert_eq!(decoded.next_seq, 1);
        assert_eq!(decoded.meta.transfer_id, [0x66; 16]);
        assert!(decoded.meta.is_chunk_committed(0).unwrap());
        assert_eq!(decoded.meta.chunk_hashes[0], [0x33; 32]);

        add_pending(&receiver, 1, [0x44; 32]);
        assert_eq!(commit_pending(&receiver, true).len(), 1);
        let appended = fs::read(&meta_path).unwrap();
        let decoded = TransferMeta::decode_file(&appended).unwrap();
        assert_eq!(decoded.journal_len, 104);
        assert_eq!(decoded.next_seq, 2);
        assert_eq!(decoded.meta.completed_chunks(), 2);

        drop(receiver);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepare_truncates_damaged_journal_tail_before_appending() {
        let (receiver, dir) = setup();
        let meta_path = receiver.meta_path.clone();
        let snapshot_len = receiver.meta.snapshot_len().unwrap();
        add_pending(&receiver, 0, [0xC1; 32]);
        assert_eq!(commit_pending(&receiver, true).len(), 1);
        let valid = fs::read(&meta_path).unwrap();
        assert_eq!(valid.len(), snapshot_len + 104);
        let mut damaged = valid.clone();
        damaged.extend_from_slice(&[0u8; 128]);
        drop(receiver);
        fs::write(&meta_path, &damaged).unwrap();

        let size = 8 * 1024 * 1024u64;
        let chunk_size = 4 * 1024 * 1024u32;
        let source_path = dir.join("source.bin");
        let metadata = fs::metadata(&source_path).unwrap();
        let source = SourceIdentity::from_metadata(&metadata).unwrap();
        let dest = dir.join("dest.bin");
        let receiver = Receiver::prepare(options_for(&dest, size, chunk_size, source)).unwrap();
        let healed = fs::read(&meta_path).unwrap();
        assert_eq!(healed.len(), valid.len());
        let decoded = TransferMeta::decode_file(&healed).unwrap();
        assert!(!decoded.truncated_tail);
        assert!(decoded.meta.is_chunk_committed(0).unwrap());

        add_pending(&receiver, 1, [0xC2; 32]);
        assert_eq!(commit_pending(&receiver, true).len(), 1);
        let appended = fs::read(&meta_path).unwrap();
        assert_eq!(appended.len(), valid.len() + 104);
        let decoded = TransferMeta::decode_file(&appended).unwrap();
        assert_eq!(decoded.next_seq, 3);
        assert_eq!(decoded.meta.completed_chunks(), 2);

        drop(receiver);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn idle_workers_grace_defers_commit_and_resets_on_active_chunk() {
        let (receiver, dir) = setup();
        add_pending(&receiver, 0, [0xD1; 32]);
        {
            let mut commit = receiver.state.commit.lock().unwrap();
            assert_eq!(commit.pending.len(), 1);
            commit.idle_since = Some(Instant::now() + Duration::from_secs(60));
        }
        assert!(commit_pending(&receiver, false).is_empty());
        {
            let commit = receiver.state.commit.lock().unwrap();
            assert_eq!(commit.pending.len(), 1);
            assert!(commit.idle_since.is_some());
        }
        {
            let mut commit = receiver.state.commit.lock().unwrap();
            commit.idle_since =
                Some(Instant::now() - IDLE_COMMIT_GRACE - Duration::from_millis(10));
        }
        assert_eq!(commit_pending(&receiver, false).len(), 1);

        {
            let mut commit = receiver.state.commit.lock().unwrap();
            commit.idle_since = Some(Instant::now());
        }
        receiver.state.mark_chunk_active();
        assert!(receiver.state.commit.lock().unwrap().idle_since.is_none());
        receiver.state.mark_chunk_inactive();

        drop(receiver);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepare_keeps_complete_v1_meta_for_finish() {
        let dir = temp_dir();
        let size = 4 * 1024 * 1024u64;
        let chunk_size = 4 * 1024 * 1024u32;
        let source = create_source(&dir.join("source.bin"), size);
        let dest = dir.join("dest.bin");
        let part_path = dir.join("dest.bin.qsync.part");
        let meta_path = dir.join("dest.bin.qsync.meta");
        let plan = ChunkPlan::new(size, chunk_size).unwrap();
        let mut meta = TransferMeta::new([0x88; 16], plan, source).unwrap();
        meta.set_chunk_committed(0, [0x55; 32]).unwrap();
        fs::write(&meta_path, meta.encode_v1().unwrap()).unwrap();
        let part = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .unwrap();
        part.set_len(size).unwrap();
        drop(part);

        let receiver = Receiver::prepare(options_for(&dest, size, chunk_size, source)).unwrap();
        let untouched = fs::read(&meta_path).unwrap();
        assert_eq!(&untouched[8..12], &META_VERSION_V1.to_be_bytes());
        assert_eq!(receiver.config().completed_chunks(), 1);

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let stats = receiver.run(listener).unwrap();
        assert_eq!(stats.completed_chunks, 1);
        receiver.finish().unwrap();
        assert!(dest.exists());
        assert!(!part_path.exists());
        assert!(!meta_path.exists());

        drop(receiver);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn prepare_rejects_middle_corrupt_meta_unless_overwrite() {
        let dir = temp_dir();
        let size = 12 * 1024 * 1024u64;
        let chunk_size = 4 * 1024 * 1024u32;
        let source = create_source(&dir.join("source.bin"), size);
        let dest = dir.join("dest.bin");
        let part_path = dir.join("dest.bin.qsync.part");
        let meta_path = dir.join("dest.bin.qsync.meta");
        let plan = ChunkPlan::new(size, chunk_size).unwrap();
        let mut meta = TransferMeta::new([0x77; 16], plan, source).unwrap();
        meta.set_chunk_committed(0, [0x10; 32]).unwrap();
        let rec1 = encode_journal_record(
            1,
            &[JournalEntry {
                chunk_id: 1,
                hash: [0x11; 32],
            }],
        )
        .unwrap();
        let rec2 = encode_journal_record(
            2,
            &[JournalEntry {
                chunk_id: 2,
                hash: [0x12; 32],
            }],
        )
        .unwrap();
        let snapshot_len = meta.snapshot_len().unwrap();
        let mut bytes = meta.encode().unwrap();
        bytes.extend_from_slice(&rec1);
        bytes.extend_from_slice(&rec2);
        bytes[snapshot_len + rec1.len() - 1] ^= 0x01;
        fs::write(&meta_path, &bytes).unwrap();
        let part = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(true)
            .open(&part_path)
            .unwrap();
        part.set_len(size).unwrap();
        drop(part);

        match Receiver::prepare(options_for(&dest, size, chunk_size, source)) {
            Ok(_) => panic!("middle journal corruption must be rejected"),
            Err(err) => assert!(
                err.to_string().contains("later valid journal record"),
                "{err}"
            ),
        }
        let mut overwrite = options_for(&dest, size, chunk_size, source);
        overwrite.overwrite = true;
        let receiver = Receiver::prepare(overwrite).unwrap();
        let fresh = fs::read(&meta_path).unwrap();
        let decoded = TransferMeta::decode_file(&fresh).unwrap();
        assert_eq!(decoded.version, META_VERSION_V2);
        assert_eq!(decoded.journal_len, 0);
        assert_eq!(decoded.meta.completed_chunks(), 0);

        drop(receiver);
        fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(test, target_os = "linux"))]
mod tests {
    use super::link_noreplace;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir() -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!(
            "qsync-rename-fallback-{}-{nanos}",
            std::process::id()
        ));
        fs::create_dir_all(&path).unwrap();
        path
    }

    #[test]
    fn link_fallback_publishes_and_removes_source() {
        let dir = temp_dir();
        let from = dir.join("data.qsync.part");
        let to = dir.join("data");
        fs::write(&from, b"new").unwrap();

        link_noreplace(&from, &to).unwrap();

        assert!(!from.exists());
        assert_eq!(fs::read(&to).unwrap(), b"new");
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn link_fallback_refuses_existing_destination() {
        let dir = temp_dir();
        let from = dir.join("data.qsync.part");
        let to = dir.join("data");
        fs::write(&from, b"new").unwrap();
        fs::write(&to, b"old").unwrap();

        let err = link_noreplace(&from, &to).unwrap_err();
        assert!(err.to_string().contains("exists"), "{err}");
        assert_eq!(fs::read(&to).unwrap(), b"old");
        assert_eq!(fs::read(&from).unwrap(), b"new");
        fs::remove_dir_all(&dir).unwrap();
    }
}
