//! Offset-based file I/O.
//!
//! These helpers never touch a shared file cursor, so multiple worker threads
//! can read or write the same file concurrently.

use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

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
}
