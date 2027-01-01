//! Sender-side aggregate bandwidth pacing shared by all data workers.

use std::sync::{Condvar, Mutex};
use std::time::{Duration, Instant};

use crate::error::{QsyncError, Result};

pub(crate) struct RateLimiter {
    rate: u64,
    state: Mutex<State>,
    wake: Condvar,
}

struct State {
    next_send: Instant,
    cancelled: bool,
}

impl RateLimiter {
    pub(crate) fn new(rate: u64, now: Instant) -> Self {
        debug_assert!(rate > 0);
        Self {
            rate,
            state: Mutex::new(State {
                next_send: now,
                cancelled: false,
            }),
            wake: Condvar::new(),
        }
    }

    /// Reserve a paced slot for `bytes` payload bytes and wait until it is due.
    ///
    /// Every worker shares one `next_send`, so reserved slots are spaced by
    /// `bytes / rate` in aggregate and idle time does not accumulate burst.
    pub(crate) fn acquire(&self, bytes: u64) -> Result<()> {
        let mut state = self
            .state
            .lock()
            .map_err(|_| QsyncError::Internal("rate limiter lock poisoned".into()))?;
        let scheduled = reserve(&mut state, bytes, self.rate, Instant::now())?;
        loop {
            if state.cancelled {
                return Err(cancelled_error());
            }
            let now = Instant::now();
            if now >= scheduled {
                return Ok(());
            }
            let remaining = scheduled.duration_since(now);
            let (guard, _) = self
                .wake
                .wait_timeout(state, remaining)
                .map_err(|_| QsyncError::Internal("rate limiter lock poisoned".into()))?;
            state = guard;
        }
    }

    /// Wake all waiters and reject future reservations so an error can abort
    /// the transfer without waiting for long low-rate sleep intervals.
    pub(crate) fn cancel(&self) {
        if let Ok(mut state) = self.state.lock() {
            if !state.cancelled {
                state.cancelled = true;
                self.wake.notify_all();
            }
        }
    }
}

fn reserve(state: &mut State, bytes: u64, rate: u64, now: Instant) -> Result<Instant> {
    if state.cancelled {
        return Err(cancelled_error());
    }
    let base = state.next_send.max(now);
    let scheduled = base
        .checked_add(duration_for(bytes, rate))
        .ok_or_else(|| QsyncError::Internal("bandwidth limit schedule overflow".into()))?;
    state.next_send = scheduled;
    Ok(scheduled)
}

fn duration_for(bytes: u64, rate: u64) -> Duration {
    let nanos = (u128::from(bytes) * 1_000_000_000u128).div_ceil(u128::from(rate));
    Duration::from_nanos(u64::try_from(nanos).unwrap_or(u64::MAX))
}

fn cancelled_error() -> QsyncError {
    QsyncError::DataConnection("transfer cancelled while waiting for bandwidth limit".into())
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::mpsc;
    use std::thread;

    use super::*;

    #[test]
    fn durations_round_up() {
        assert_eq!(duration_for(1, 3), Duration::from_nanos(333_333_334));
        assert_eq!(
            duration_for(1024 * 1024, 1024 * 1024),
            Duration::from_secs(1)
        );
        assert_eq!(
            duration_for(512 * 1024, 1024 * 1024),
            Duration::from_millis(500)
        );
        assert_eq!(duration_for(0, 1000), Duration::ZERO);
    }

    #[test]
    fn paces_first_and_subsequent_frames() {
        let limiter = RateLimiter::new(10_000_000, Instant::now());
        let start = Instant::now();
        limiter.acquire(100_000).unwrap();
        let first = start.elapsed();
        assert!(first >= Duration::from_millis(8), "first wait {first:?}");
        limiter.acquire(100_000).unwrap();
        let total = start.elapsed();
        assert!(total >= Duration::from_millis(18), "total wait {total:?}");
    }

    #[test]
    fn idle_gap_does_not_accumulate_burst() {
        let limiter = RateLimiter::new(10_000_000, Instant::now());
        limiter.acquire(100_000).unwrap();
        thread::sleep(Duration::from_millis(30));
        let start = Instant::now();
        limiter.acquire(100_000).unwrap();
        let waited = start.elapsed();
        assert!(
            waited >= Duration::from_millis(8),
            "idle gap should not allow an immediate frame, waited {waited:?}"
        );
    }

    #[test]
    fn concurrent_workers_share_aggregate_rate() {
        let limiter = Arc::new(RateLimiter::new(10_000_000, Instant::now()));
        let start = Instant::now();
        let mut handles = Vec::new();
        for _ in 0..4 {
            let limiter = Arc::clone(&limiter);
            handles.push(thread::spawn(move || {
                for _ in 0..3 {
                    limiter.acquire(100_000).unwrap();
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }
        let elapsed = start.elapsed();
        assert!(
            elapsed >= Duration::from_millis(100),
            "12 frames at 10 MB/s should take at least 100ms, took {elapsed:?}"
        );
    }

    #[test]
    fn cancel_wakes_waiter_and_rejects_acquire() {
        let limiter = Arc::new(RateLimiter::new(1000, Instant::now()));
        let (tx, rx) = mpsc::channel();
        let waiter = Arc::clone(&limiter);
        let handle = thread::spawn(move || {
            let result = waiter.acquire(1_000_000);
            let _ = tx.send(result);
        });
        thread::sleep(Duration::from_millis(30));
        limiter.cancel();
        let result = rx
            .recv_timeout(Duration::from_secs(2))
            .expect("cancel did not wake waiter");
        assert!(result.is_err());
        handle.join().unwrap();
        assert!(limiter.acquire(1).is_err());
    }
}
