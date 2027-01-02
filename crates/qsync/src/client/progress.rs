//! Progress rendering and throughput helpers for send and sender commands.

use std::io::IsTerminal;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant};

use qsync_core::checkpoint::Bitmap;
use qsync_core::transfer::sender::Progress;

const PROGRESS_INTERVAL: Duration = Duration::from_secs(1);
const PROGRESS_LOG_INTERVAL: Duration = Duration::from_secs(10);
const MIB: f64 = 1024.0 * 1024.0;
const GIB: f64 = 1024.0 * MIB;

/// Bytes already committed before this run, derived from the resume bitmap.
pub(super) fn completed_bytes(bitmap: &Bitmap, chunk_size: u32, file_size: u64) -> u64 {
    let chunk_size = u64::from(chunk_size);
    (0..bitmap.chunk_count())
        .filter(|id| bitmap.is_set(*id).unwrap_or(false))
        .map(|id| {
            let offset = id.saturating_mul(chunk_size);
            file_size.saturating_sub(offset).min(chunk_size)
        })
        .sum()
}

/// Refresh a one-line progress display on a TTY, or log every 10 seconds /
/// 10 percent otherwise. Clears the TTY line when stopped.
pub(super) fn spawn_progress(
    progress: Arc<Progress>,
    total_bytes: u64,
    resumed_bytes: u64,
) -> (mpsc::Sender<()>, thread::JoinHandle<()>) {
    let (stop_tx, stop_rx) = mpsc::channel::<()>();
    let handle = thread::Builder::new()
        .name("qsync-progress".into())
        .spawn(move || {
            let interactive = std::io::stderr().is_terminal();
            let mut last_bytes = 0u64;
            let mut last_sample = Instant::now();
            let mut last_log = last_sample;
            let mut last_percent = 0u64;
            let mut rate = 0.0f64;
            loop {
                match stop_rx.recv_timeout(PROGRESS_INTERVAL) {
                    Ok(()) | Err(RecvTimeoutError::Disconnected) => break,
                    Err(RecvTimeoutError::Timeout) => {}
                }
                let now = Instant::now();
                let bytes = progress.bytes();
                let elapsed = now.duration_since(last_sample).as_secs_f64();
                if elapsed > 0.0 {
                    let instant = bytes.saturating_sub(last_bytes) as f64 / MIB / elapsed;
                    rate = if rate == 0.0 {
                        instant
                    } else {
                        rate * 0.7 + instant * 0.3
                    };
                }
                last_bytes = bytes;
                last_sample = now;

                let done = resumed_bytes.saturating_add(bytes).min(total_bytes);
                let percent = done
                    .saturating_mul(100)
                    .checked_div(total_bytes)
                    .unwrap_or(100);
                let line = format_progress(done, total_bytes, rate);
                if interactive {
                    eprint!("\r{line}\x1b[K");
                } else if now.duration_since(last_log) >= PROGRESS_LOG_INTERVAL
                    || percent / 10 > last_percent / 10
                {
                    eprintln!("{line}");
                    last_log = now;
                }
                last_percent = percent;
            }
            if interactive {
                eprint!("\r\x1b[2K");
            }
        })
        .expect("spawn progress thread");
    (stop_tx, handle)
}

fn format_progress(done: u64, total: u64, rate_mib_s: f64) -> String {
    let percent = if total == 0 {
        100.0
    } else {
        done.min(total) as f64 / total as f64 * 100.0
    };
    let (unit, scale) = if total as f64 >= GIB {
        ("GiB", GIB)
    } else if total as f64 >= MIB {
        ("MiB", MIB)
    } else {
        ("KiB", 1024.0)
    };
    let eta_seconds = if done >= total {
        0.0
    } else if rate_mib_s > 0.01 {
        (total - done) as f64 / (rate_mib_s * MIB)
    } else {
        f64::INFINITY
    };
    format!(
        "qsync: {:5.1}% {:.2}/{:.2} {unit} {:6.1} MiB/s ETA {}",
        percent,
        done as f64 / scale,
        total as f64 / scale,
        rate_mib_s,
        format_eta(eta_seconds)
    )
}

fn format_eta(seconds: f64) -> String {
    if !seconds.is_finite() {
        return "--".into();
    }
    let seconds = seconds.ceil().max(0.0) as u64;
    if seconds >= 3600 {
        format!("{}h{:02}m", seconds / 3600, (seconds % 3600) / 60)
    } else if seconds >= 60 {
        format!("{}m{:02}s", seconds / 60, seconds % 60)
    } else {
        format!("{seconds}s")
    }
}

pub(super) fn throughput_mib_s(bytes: u64, elapsed: Duration) -> f64 {
    if elapsed.is_zero() {
        return 0.0;
    }
    bytes as f64 / (1024.0 * 1024.0) / elapsed.as_secs_f64()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_eta() {
        assert_eq!(format_eta(0.0), "0s");
        assert_eq!(format_eta(59.2), "1m00s");
        assert_eq!(format_eta(65.0), "1m05s");
        assert_eq!(format_eta(3600.0), "1h00m");
        assert_eq!(format_eta(3661.0), "1h01m");
        assert_eq!(format_eta(f64::INFINITY), "--");
    }

    #[test]
    fn formats_progress_line() {
        let line = format_progress(5 * 1024 * 1024, 10 * 1024 * 1024, 5.0);
        assert!(line.contains("50.0%"), "{line}");
        assert!(line.contains("5.00/10.00 MiB"), "{line}");
        assert!(line.contains("5.0 MiB/s"), "{line}");

        let line = format_progress(1024 * 1024 * 1024, 10 * 1024 * 1024 * 1024, 100.0);
        assert!(line.contains("1.00/10.00 GiB"), "{line}");
    }

    #[test]
    fn computes_resumed_bytes_from_bitmap() {
        let mut bitmap = Bitmap::new(3).unwrap();
        bitmap.set(0).unwrap();
        bitmap.set(2).unwrap();
        assert_eq!(
            completed_bytes(&bitmap, 4 * 1024 * 1024, 9 * 1024 * 1024),
            5 * 1024 * 1024
        );
    }
}
