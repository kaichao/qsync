//! Offset-based file I/O.
//!
//! These helpers never touch a shared file cursor, so multiple worker threads
//! can read or write the same file concurrently.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::sync::Arc;

use crate::error::Result;

/// Read exactly `buf.len()` bytes starting at `offset`, handling short reads.
pub fn read_exact_at(file: &File, mut buf: &mut [u8], mut offset: u64) -> Result<()> {
    while !buf.is_empty() {
        let read = file.read_at(buf, offset)?;
        if read == 0 {
            return Err(
                io::Error::new(io::ErrorKind::UnexpectedEof, "source file truncated").into(),
            );
        }
        offset += read as u64;
        buf = &mut buf[read..];
    }
    Ok(())
}

/// Write all bytes starting at `offset`, handling short writes.
pub fn write_all_at(file: &File, mut data: &[u8], mut offset: u64) -> Result<()> {
    while !data.is_empty() {
        let written = file.write_at(data, offset)?;
        if written == 0 {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "write_at returned 0").into());
        }
        offset += written as u64;
        data = &data[written..];
    }
    Ok(())
}

/// Shared mapping used by parallel receiver workers.
///
/// Concurrent `pwrite` calls on one file serialize on the inode lock, while
/// workers writing disjoint ranges through a shared mapping do not. The file
/// must be fully allocated before mapping so writes cannot fail with SIGBUS
/// after a successful prepare.
#[cfg(target_os = "linux")]
pub struct MappedWriter {
    ptr: *mut u8,
    len: usize,
}

#[cfg(target_os = "linux")]
// SAFETY: workers only write disjoint ranges through the shared mapping; the
// mapping address and length stay valid until `Drop` unmaps them.
unsafe impl Send for MappedWriter {}
#[cfg(target_os = "linux")]
// SAFETY: shared immutable access only exposes `write_all_at`, which performs
// byte writes within validated, non-overlapping ranges using raw pointers.
unsafe impl Sync for MappedWriter {}

#[cfg(target_os = "linux")]
impl MappedWriter {
    pub fn new(file: &File, len: u64) -> Option<Self> {
        use std::os::fd::AsRawFd;

        if len == 0 {
            return None;
        }
        let len = usize::try_from(len).ok()?;
        // SAFETY: the fd is valid, the mapping covers the file's allocated
        // length, and MAP_FAILED is checked before constructing the wrapper.
        let ptr = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                file.as_raw_fd(),
                0,
            )
        };
        if ptr == libc::MAP_FAILED {
            return None;
        }
        Some(Self {
            ptr: ptr.cast::<u8>(),
            len,
        })
    }

    pub fn write_all_at(&self, data: &[u8], offset: u64) -> Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let start = usize::try_from(offset).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "mmap write offset overflow")
        })?;
        let end = start.checked_add(data.len()).ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, "mmap write range overflow")
        })?;
        if end > self.len {
            return Err(
                io::Error::new(io::ErrorKind::InvalidInput, "mmap write out of bounds").into(),
            );
        }
        // SAFETY: `start..end` is within the mapping and callers write
        // disjoint byte ranges, so the source and destination do not overlap.
        unsafe {
            std::ptr::copy_nonoverlapping(data.as_ptr(), self.ptr.add(start), data.len());
        }
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for MappedWriter {
    fn drop(&mut self) {
        // SAFETY: the pointer and length came from a successful `mmap` call
        // and are unmapped exactly once here.
        unsafe {
            libc::munmap(self.ptr.cast(), self.len);
        }
    }
}

/// Destination writer with a pwrite fallback.
#[derive(Clone)]
pub enum OutputWriter {
    Pwrite(Arc<File>),
    #[cfg(target_os = "linux")]
    Mmap(Arc<MappedWriter>),
}

impl OutputWriter {
    /// Select the mapped path only when explicitly enabled, the file length is
    /// backed by allocated blocks, and Linux mmap succeeds.
    pub fn new(file: Arc<File>, file_size: u64, allow_mmap: bool) -> Self {
        #[cfg(target_os = "linux")]
        if allow_mmap && file_is_allocated(&file, file_size) {
            if let Some(mapped) = MappedWriter::new(&file, file_size) {
                return Self::Mmap(Arc::new(mapped));
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = (file_size, allow_mmap);
        Self::Pwrite(file)
    }

    pub fn write_all_at(&self, data: &[u8], offset: u64) -> Result<()> {
        match self {
            Self::Pwrite(file) => write_all_at(file, data, offset),
            #[cfg(target_os = "linux")]
            Self::Mmap(mapped) => mapped.write_all_at(data, offset),
        }
    }
}

#[cfg(target_os = "linux")]
fn file_is_allocated(file: &File, file_size: u64) -> bool {
    use std::os::unix::fs::MetadataExt;

    file_size > 0
        && file
            .metadata()
            .map(|metadata| metadata.blocks().saturating_mul(512) >= file_size)
            .unwrap_or(false)
}

/// Reserve the output length. On Linux use `fallocate` so ENOSPC is reported
/// before data transfer; fall back to `set_len` when the filesystem does not
/// support allocation.
#[cfg(target_os = "linux")]
pub fn preallocate(file: &File, len: u64) -> Result<()> {
    use std::os::fd::AsRawFd;

    if len == 0 {
        return Ok(());
    }
    let fallocate_len = libc::off_t::try_from(len).map_err(|_| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "file is too large for fallocate",
        )
    })?;
    loop {
        let result = unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, fallocate_len) };
        if result == 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EINTR) => continue,
            Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS) => {
                file.set_len(len)?;
                return Ok(());
            }
            _ => return Err(err.into()),
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub fn preallocate(file: &File, len: u64) -> Result<()> {
    file.set_len(len)?;
    Ok(())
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
            "qsync-fileio-{tag}-{}-{nanos}.bin",
            std::process::id()
        ))
    }

    #[test]
    fn writes_and_reads_at_offsets() {
        let path = temp_path("offset");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();

        preallocate(&file, 16).unwrap();
        write_all_at(&file, b"hello", 4).unwrap();

        let mut buf = [0u8; 5];
        read_exact_at(&file, &mut buf, 4).unwrap();
        assert_eq!(&buf, b"hello");
        assert_eq!(file.metadata().unwrap().len(), 16);

        drop(file);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn zero_length_preallocation_is_valid() {
        let path = temp_path("zero");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        preallocate(&file, 0).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 0);
        drop(file);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn output_writer_pwrite_and_mmap_paths_write_offsets() {
        let path = temp_path("writer");
        let len = 64 * 1024;
        for allow_mmap in [false, true] {
            let file = OpenOptions::new()
                .create(true)
                .read(true)
                .write(true)
                .truncate(true)
                .open(&path)
                .unwrap();
            preallocate(&file, len).unwrap();
            let file = Arc::new(file);
            #[cfg(target_os = "linux")]
            let expect_mmap = allow_mmap && file_is_allocated(&file, len);
            let writer = OutputWriter::new(Arc::clone(&file), len, allow_mmap);
            #[cfg(target_os = "linux")]
            if expect_mmap {
                assert!(matches!(writer, OutputWriter::Mmap(_)));
            }
            writer.write_all_at(b"hello", 4).unwrap();
            writer.write_all_at(b"tail", len - 4).unwrap();
            drop(writer);

            let mut head = [0u8; 5];
            read_exact_at(&file, &mut head, 4).unwrap();
            assert_eq!(&head, b"hello");
            let mut tail = [0u8; 4];
            read_exact_at(&file, &mut tail, len - 4).unwrap();
            assert_eq!(&tail, b"tail");
            drop(file);
            std::fs::remove_file(&path).ok();
        }
    }

    #[test]
    fn output_writer_falls_back_for_sparse_file() {
        let path = temp_path("sparse-writer");
        let len = 64 * 1024;
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        file.set_len(len).unwrap();
        let file = Arc::new(file);
        let writer = OutputWriter::new(Arc::clone(&file), len, true);
        #[cfg(target_os = "linux")]
        if !file_is_allocated(&file, len) {
            assert!(matches!(writer, OutputWriter::Pwrite(_)));
        }
        writer.write_all_at(b"hello", 4).unwrap();
        drop(writer);

        let mut head = [0u8; 5];
        read_exact_at(&file, &mut head, 4).unwrap();
        assert_eq!(&head, b"hello");
        drop(file);
        std::fs::remove_file(&path).ok();
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn mapped_writer_rejects_out_of_bounds_writes() {
        let path = temp_path("mapped-bounds");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        preallocate(&file, 4096).unwrap();
        let mapped = MappedWriter::new(&file, 4096).unwrap();
        assert!(mapped.write_all_at(b"x", 4096).is_err());
        assert!(mapped.write_all_at(&[0u8; 8], 4092).is_err());
        mapped.write_all_at(&[1u8; 4], 4092).unwrap();
        drop(mapped);
        drop(file);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn reading_past_eof_is_an_error() {
        let path = temp_path("eof");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        preallocate(&file, 4).unwrap();

        let mut buf = [0u8; 5];
        assert!(read_exact_at(&file, &mut buf, 0).is_err());

        drop(file);
        std::fs::remove_file(&path).ok();
    }
}
