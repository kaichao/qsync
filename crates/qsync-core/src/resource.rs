//! Memory budget and buffer-pool sizing (M2).
//!
//! v0.1 budget = min(user_limit, MemAvailable * 20%, 1 GiB).
//! The budget check is intentionally simple; no runtime auto-tuning.
