//! Offset-based file I/O.
//!
//! These helpers never touch a shared file cursor, so multiple worker threads
//! can read or write the same file concurrently.

use std::alloc::{Layout, alloc_zeroed, dealloc};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::ptr::NonNull;

use crate::error::Result;

/// Alignment used by the prototype C2 direct I/O write path.
pub const DIRECT_IO_ALIGNMENT: usize = 4096;

/// Fixed-size heap buffer whose base address is aligned for direct I/O.
pub struct AlignedBuffer {
    ptr: NonNull<u8>,
    layout: Layout,
}

impl AlignedBuffer {
    pub fn new(len: usize) -> io::Result<Self> {
        if len == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "aligned buffer must not be empty",
            ));
        }
        let layout = Layout::from_size_align(len, DIRECT_IO_ALIGNMENT).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "invalid aligned buffer size")
        })?;
        // SAFETY: `layout` has non-zero size, and the returned pointer is
        // checked for null before being stored in `NonNull`.
        let ptr = unsafe { alloc_zeroed(layout) };
        let ptr = NonNull::new(ptr)
            .ok_or_else(|| io::Error::new(io::ErrorKind::OutOfMemory, "allocate aligned buffer"))?;
        Ok(Self { ptr, layout })
    }

    pub fn len(&self) -> usize {
        self.layout.size()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn as_slice(&self) -> &[u8] {
        // SAFETY: `ptr` is valid and initialized for `layout.size()` bytes.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), self.layout.size()) }
    }

    pub fn as_mut_slice(&mut self) -> &mut [u8] {
        // SAFETY: `ptr` is valid and exclusively borrowed for `layout.size()`
        // bytes.
        unsafe { std::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.layout.size()) }
    }
}

impl Drop for AlignedBuffer {
    fn drop(&mut self) {
        // SAFETY: `ptr` was allocated with this exact layout in `new`.
        unsafe { dealloc(self.ptr.as_ptr(), self.layout) };
    }
}

/// Return true when an offset and length satisfy direct I/O alignment.
pub fn is_direct_io_aligned(offset: u64, len: usize) -> bool {
    len != 0 && offset % DIRECT_IO_ALIGNMENT as u64 == 0 && len % DIRECT_IO_ALIGNMENT == 0
}

/// Open an existing file for direct I/O reads and writes.
#[cfg(target_os = "linux")]
pub fn open_direct_write(path: &Path) -> io::Result<File> {
    use std::fs::OpenOptions;
    use std::os::unix::fs::OpenOptionsExt;

    OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(libc::O_DIRECT)
        .open(path)
}

#[cfg(not(target_os = "linux"))]
pub fn open_direct_write(_path: &Path) -> io::Result<File> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "direct I/O is only supported on Linux",
    ))
}

/// Return true when an error means direct I/O is unavailable on this file or
/// filesystem and the caller should fall back to buffered I/O.
pub fn direct_io_unsupported(err: &io::Error) -> bool {
    if err.kind() == io::ErrorKind::Unsupported {
        return true;
    }
    matches!(
        err.raw_os_error(),
        Some(libc::EINVAL) | Some(libc::EOPNOTSUPP) | Some(libc::ENOSYS)
    )
}

/// Write aligned bytes through a direct I/O descriptor, handling short writes.
pub fn write_all_direct_at(file: &File, data: &[u8], offset: u64) -> io::Result<()> {
    if data.is_empty() {
        return Ok(());
    }
    if !is_direct_io_aligned(offset, data.len())
        || data.as_ptr() as usize % DIRECT_IO_ALIGNMENT != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "direct I/O write is not aligned",
        ));
    }
    let mut remaining = data;
    let mut current = offset;
    while !remaining.is_empty() {
        let written = file.write_at(remaining, current)?;
        if written == 0 {
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                "write_at returned 0",
            ));
        }
        if written % DIRECT_IO_ALIGNMENT != 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "direct I/O short write is not aligned",
            ));
        }
        current += written as u64;
        remaining = &remaining[written..];
    }
    Ok(())
}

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

    #[test]
    fn aligned_buffer_is_aligned_for_direct_io() {
        let mut buffer = AlignedBuffer::new(DIRECT_IO_ALIGNMENT * 2).unwrap();
        assert_eq!(buffer.len(), DIRECT_IO_ALIGNMENT * 2);
        assert!(!buffer.is_empty());
        assert_eq!(buffer.as_slice().as_ptr() as usize % DIRECT_IO_ALIGNMENT, 0);
        buffer.as_mut_slice()[0] = 0x5a;
        assert_eq!(buffer.as_slice()[0], 0x5a);
        assert!(AlignedBuffer::new(0).is_err());
    }

    #[test]
    fn direct_io_alignment_requires_aligned_offset_and_length() {
        assert!(is_direct_io_aligned(0, DIRECT_IO_ALIGNMENT));
        assert!(is_direct_io_aligned(
            DIRECT_IO_ALIGNMENT as u64,
            DIRECT_IO_ALIGNMENT * 2
        ));
        assert!(!is_direct_io_aligned(1, DIRECT_IO_ALIGNMENT));
        assert!(!is_direct_io_aligned(0, DIRECT_IO_ALIGNMENT - 1));
        assert!(!is_direct_io_aligned(0, 0));
    }

    #[test]
    fn classifies_unsupported_direct_io_errors() {
        for errno in [libc::EINVAL, libc::EOPNOTSUPP, libc::ENOSYS] {
            assert!(direct_io_unsupported(&io::Error::from_raw_os_error(errno)));
        }
        assert!(direct_io_unsupported(&io::Error::new(
            io::ErrorKind::Unsupported,
            "unsupported"
        )));
        assert!(!direct_io_unsupported(&io::Error::from_raw_os_error(
            libc::ENOSPC
        )));
        assert!(!direct_io_unsupported(&io::Error::other("other")));
    }

    #[test]
    fn write_all_direct_at_rejects_unaligned_requests() {
        let path = temp_path("direct-align");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        let buffer = AlignedBuffer::new(DIRECT_IO_ALIGNMENT).unwrap();

        let unaligned_offset = write_all_direct_at(&file, buffer.as_slice(), 1).unwrap_err();
        assert_eq!(unaligned_offset.kind(), io::ErrorKind::InvalidInput);
        let unaligned_slice = write_all_direct_at(&file, &buffer.as_slice()[1..], 0).unwrap_err();
        assert_eq!(unaligned_slice.kind(), io::ErrorKind::InvalidInput);

        drop(file);
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn direct_open_and_write_when_filesystem_supports_it() {
        let path = temp_path("direct-write");
        let file = OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(true)
            .open(&path)
            .unwrap();
        preallocate(&file, DIRECT_IO_ALIGNMENT as u64).unwrap();

        match open_direct_write(&path) {
            Ok(direct) => {
                let mut buffer = AlignedBuffer::new(DIRECT_IO_ALIGNMENT).unwrap();
                buffer.as_mut_slice().fill(0x5a);
                match write_all_direct_at(&direct, buffer.as_slice(), 0) {
                    Ok(()) => {
                        direct.sync_data().unwrap();
                        let bytes = std::fs::read(&path).unwrap();
                        assert_eq!(bytes, vec![0x5a; DIRECT_IO_ALIGNMENT]);
                    }
                    Err(err) if direct_io_unsupported(&err) => {}
                    Err(err) => panic!("unexpected direct write error: {err}"),
                }
                drop(direct);
            }
            Err(err) if direct_io_unsupported(&err) => {}
            Err(err) => panic!("unexpected direct open error: {err}"),
        }

        drop(file);
        std::fs::remove_file(&path).ok();
    }
}
