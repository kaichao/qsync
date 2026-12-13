//! Memory budget and buffer-pool sizing (M2).
//!
//! v0.1 budget = min(user_limit, MemAvailable * 20%, 1 GiB).
//! The budget check is intentionally simple; no runtime auto-tuning.

use std::fs;

use crate::config::{DEFAULT_BUFFER_SIZE, DEFAULT_MEMORY_CAP, DEFAULT_READ_BUFFER_SIZE};
use crate::error::{QsyncError, Result};

/// Fixed process overhead assumed by the budget check.
pub const FIXED_OVERHEAD_BYTES: u64 = 8 * 1024 * 1024;
/// Conservative QUIC connection-level buffer estimate. The 64 MiB socket
/// option is doubled by the kernel, so one direction can reserve 128 MiB.
pub const QUIC_CONNECTION_OVERHEAD_BYTES: u64 = 128 * 1024 * 1024;
/// Conservative QUIC per-stream receive-window estimate.
pub const QUIC_STREAM_OVERHEAD_BYTES: u64 = 8 * 1024 * 1024;
/// `MemAvailable` is divided by this value to obtain the 20% budget.
const MEMORY_RATIO_DIVISOR: u64 = 5;

/// Extra process memory assumed for a QUIC data plane.
pub fn quic_overhead(parallel: usize) -> u64 {
    QUIC_CONNECTION_OVERHEAD_BYTES + parallel as u64 * QUIC_STREAM_OVERHEAD_BYTES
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
    fn quic_overhead_scales_with_streams() {
        assert_eq!(quic_overhead(0), QUIC_CONNECTION_OVERHEAD_BYTES);
        assert_eq!(
            quic_overhead(8),
            QUIC_CONNECTION_OVERHEAD_BYTES + 8 * QUIC_STREAM_OVERHEAD_BYTES
        );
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
