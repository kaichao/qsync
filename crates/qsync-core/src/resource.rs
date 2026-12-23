//! Memory budget and buffer-pool sizing (M2).
//!
//! v0.1 budget = min(user_limit, MemAvailable * 20%, 1 GiB).
//! The budget check is intentionally simple; no runtime auto-tuning.

use std::fs;

use crate::config::{
    DEFAULT_BUFFER_SIZE, DEFAULT_MEMORY_CAP, DEFAULT_READ_BUFFER_SIZE,
    RECEIVER_SINGLE_WRITER_BATCH_BYTES, RECEIVER_SINGLE_WRITER_INFLIGHT_FRAMES,
};
use crate::error::{QsyncError, Result};
use crate::protocol::frame::MAX_FRAME_PAYLOAD;

/// Fixed process overhead assumed by the budget check.
pub const FIXED_OVERHEAD_BYTES: u64 = 8 * 1024 * 1024;
/// Per-connection QUIC runtime, endpoint, TLS and connection state.
pub const QUIC_CONNECTION_OVERHEAD_BYTES: u64 = 8 * 1024 * 1024;
/// Conservative QUIC per-stream receive-window estimate.
pub const QUIC_STREAM_OVERHEAD_BYTES: u64 = 8 * 1024 * 1024;
/// One shared frame pool for all QUIC connections.
pub const QUIC_FRAME_POOL_BYTES: u64 = 64 * 1024 * 1024;
/// Smallest per-socket UDP buffer. A larger `--quic-udp-buffer` budget is
/// split evenly across connections; below this floor the per-socket request
/// is clamped upward.
pub const MIN_QUIC_UDP_BUFFER_BYTES: u64 = 4 * 1024 * 1024;
/// `MemAvailable` is divided by this value to obtain the 20% budget.
const MEMORY_RATIO_DIVISOR: u64 = 5;

/// Per-connection share of the `--quic-udp-buffer` total budget.
pub fn quic_udp_buffer_per_connection(total: u64, connections: usize) -> u64 {
    let connections = connections.max(1) as u64;
    (total / connections).max(MIN_QUIC_UDP_BUFFER_BYTES)
}

/// Extra process memory assumed for a QUIC data plane with `connections`
/// independent connections and `parallel` total streams.
pub fn quic_overhead(parallel: usize, connections: usize, udp_buffer: u64) -> u64 {
    let connections = connections.max(1);
    let per_socket = quic_udp_buffer_per_connection(udp_buffer, connections);
    let udp_total = per_socket.saturating_mul(connections as u64);
    // The kernel doubles SO_RCVBUF/SO_SNDBUF; reserve both.
    udp_total
        .saturating_mul(2)
        .saturating_add(QUIC_FRAME_POOL_BYTES)
        .saturating_add(connections as u64 * QUIC_CONNECTION_OVERHEAD_BYTES)
        .saturating_add(parallel as u64 * QUIC_STREAM_OVERHEAD_BYTES)
}

/// Bounded queue and coalescing buffer used by the C1 prototype.
pub fn single_writer_overhead(parallel: usize) -> u64 {
    let queued_frames = parallel
        .max(1)
        .saturating_mul(RECEIVER_SINGLE_WRITER_INFLIGHT_FRAMES) as u64;
    queued_frames
        .saturating_mul(MAX_FRAME_PAYLOAD as u64)
        .saturating_add(RECEIVER_SINGLE_WRITER_BATCH_BYTES as u64)
}

/// Per-worker aligned frame buffer used by the C2 prototype.
pub fn direct_io_overhead(parallel: usize) -> u64 {
    parallel.max(1) as u64 * MAX_FRAME_PAYLOAD as u64
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryBudget {
    pub available: u64,
    pub budget: u64,
    pub required: u64,
}

impl MemoryBudget {
    /// Read `MemAvailable`, apply the 20% / 1 GiB cap, and check that the
    /// configured number of parallel connections fits.
    pub fn detect(user_limit: Option<u64>, parallel: usize) -> Result<Self> {
        Self::detect_with_extra(user_limit, parallel, 0)
    }

    /// Like [`detect`](Self::detect), with additional fixed bytes reserved for
    /// transport-specific buffers.
    pub fn detect_with_extra(user_limit: Option<u64>, parallel: usize, extra: u64) -> Result<Self> {
        let available = read_mem_available()?;
        Self::from_available_with_extra(user_limit, parallel, available, extra)
    }

    /// Pure budget calculation, separated from `/proc/meminfo` for tests.
    pub fn from_available(
        user_limit: Option<u64>,
        parallel: usize,
        available: u64,
    ) -> Result<Self> {
        Self::from_available_with_extra(user_limit, parallel, available, 0)
    }

    fn from_available_with_extra(
        user_limit: Option<u64>,
        parallel: usize,
        available: u64,
        extra: u64,
    ) -> Result<Self> {
        let automatic = (available / MEMORY_RATIO_DIVISOR).min(DEFAULT_MEMORY_CAP as u64);
        let budget = user_limit.map_or(automatic, |limit| limit.min(automatic));
        let per_worker = (DEFAULT_BUFFER_SIZE + DEFAULT_READ_BUFFER_SIZE) as u64;
        let required = parallel as u64 * per_worker + FIXED_OVERHEAD_BYTES + extra;
        if required > budget {
            let hint = if user_limit.is_some_and(|limit| limit < automatic) {
                "raise --memory-limit"
            } else {
                "lower --parallel or free memory"
            };
            return Err(QsyncError::Config(format!(
                "memory budget is {budget} bytes (MemAvailable {available} bytes), but {parallel} parallel connections need at least {required} bytes; {hint}"
            )));
        }
        Ok(Self {
            available,
            budget,
            required,
        })
    }
}

fn read_mem_available() -> Result<u64> {
    let meminfo = fs::read_to_string("/proc/meminfo")
        .map_err(|err| QsyncError::Internal(format!("read /proc/meminfo: {err}")))?;
    parse_mem_available(&meminfo)
}

fn parse_mem_available(meminfo: &str) -> Result<u64> {
    for line in meminfo.lines() {
        let Some(rest) = line.strip_prefix("MemAvailable:") else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let value = fields
            .next()
            .ok_or_else(|| QsyncError::Internal("MemAvailable has no value".into()))?;
        let unit = fields.next().unwrap_or("kB");
        let value = value.parse::<u64>().map_err(|err| {
            QsyncError::Internal(format!("parse MemAvailable value {value:?}: {err}"))
        })?;
        let multiplier = match unit {
            "kB" => 1024u64,
            "B" => 1,
            other => {
                return Err(QsyncError::Internal(format!(
                    "unsupported MemAvailable unit {other:?}"
                )));
            }
        };
        return value
            .checked_mul(multiplier)
            .ok_or_else(|| QsyncError::Internal("MemAvailable value overflows u64".into()));
    }
    Err(QsyncError::Internal(
        "MemAvailable not found in /proc/meminfo".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quic_overhead_scales_with_streams_and_connections() {
        let one = quic_overhead(8, 1, 64 * 1024 * 1024);
        let four = quic_overhead(8, 4, 64 * 1024 * 1024);
        assert!(four > one);
        assert_eq!(
            one,
            64 * 1024 * 1024 * 2
                + QUIC_FRAME_POOL_BYTES
                + QUIC_CONNECTION_OVERHEAD_BYTES
                + 8 * QUIC_STREAM_OVERHEAD_BYTES
        );
    }

    #[test]
    fn quic_udp_buffer_is_split_with_a_floor() {
        assert_eq!(
            quic_udp_buffer_per_connection(64 * 1024 * 1024, 1),
            64 * 1024 * 1024
        );
        assert_eq!(
            quic_udp_buffer_per_connection(64 * 1024 * 1024, 16),
            MIN_QUIC_UDP_BUFFER_BYTES
        );
        assert_eq!(
            quic_udp_buffer_per_connection(8 * 1024 * 1024, 16),
            MIN_QUIC_UDP_BUFFER_BYTES
        );
    }

    #[test]
    fn single_writer_overhead_covers_queue_and_batch() {
        assert_eq!(
            single_writer_overhead(8),
            8 * RECEIVER_SINGLE_WRITER_INFLIGHT_FRAMES as u64 * MAX_FRAME_PAYLOAD as u64
                + RECEIVER_SINGLE_WRITER_BATCH_BYTES as u64
        );
        assert_eq!(
            single_writer_overhead(0),
            RECEIVER_SINGLE_WRITER_INFLIGHT_FRAMES as u64 * MAX_FRAME_PAYLOAD as u64
                + RECEIVER_SINGLE_WRITER_BATCH_BYTES as u64
        );
    }

    #[test]
    fn direct_io_overhead_is_one_frame_per_worker() {
        assert_eq!(direct_io_overhead(8), 8 * MAX_FRAME_PAYLOAD as u64);
        assert_eq!(direct_io_overhead(0), MAX_FRAME_PAYLOAD as u64);
    }

    #[test]
    fn auto_budget_uses_twenty_percent() {
        let budget = MemoryBudget::from_available(None, 8, 100 * 1024 * 1024).unwrap();
        assert_eq!(budget.budget, 20 * 1024 * 1024);
    }

    #[test]
    fn auto_budget_caps_at_one_gib() {
        let budget = MemoryBudget::from_available(None, 8, 64 * 1024 * 1024 * 1024).unwrap();
        assert_eq!(budget.budget, DEFAULT_MEMORY_CAP as u64);
    }

    #[test]
    fn explicit_limit_is_a_cap() {
        let budget =
            MemoryBudget::from_available(Some(32 * 1024 * 1024), 8, 1024 * 1024 * 1024).unwrap();
        assert_eq!(budget.budget, 32 * 1024 * 1024);
    }

    #[test]
    fn rejects_budget_below_required() {
        let err =
            MemoryBudget::from_available(Some(4 * 1024 * 1024), 8, 1024 * 1024 * 1024).unwrap_err();
        assert_eq!(err.exit_code(), 2);
        assert!(err.to_string().contains("raise --memory-limit"));
    }

    #[test]
    fn automatic_budget_hint_does_not_suggest_raising_the_limit() {
        let err = MemoryBudget::from_available(None, 32, 100 * 1024 * 1024).unwrap_err();
        assert!(err.to_string().contains("lower --parallel or free memory"));
    }

    #[test]
    fn parses_mem_available_in_kib() {
        let meminfo = "MemTotal:       16384 kB\nMemAvailable:   8192 kB\n";
        assert_eq!(parse_mem_available(meminfo).unwrap(), 8192 * 1024);
    }

    #[test]
    fn rejects_meminfo_without_available() {
        assert!(parse_mem_available("MemTotal: 16384 kB\n").is_err());
    }
}
