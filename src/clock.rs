//! The process's one wall clock in microseconds since the Unix epoch, read
//! off the monotonic clock: [`unix_us`] turns an [`Instant`] into it, from a
//! single anchor taken the first time it's asked - so two instants map to
//! values exactly as far apart as they are, and a wall-clock step (NTP
//! syncing after boot) never makes it jump or run backwards.
//!
//! Topics stamp every write with it ([`crate::WriteMeta::written_at_unix_us`])
//! and recordings measure their timestamps on it, so what an executor
//! computed from those stamps live, a replay computes from the very same
//! numbers.

use std::sync::OnceLock;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

/// The instant the clock was anchored at, and the wall clock then.
fn anchor() -> (Instant, u64) {
    static ANCHOR: OnceLock<(Instant, u64)> = OnceLock::new();
    *ANCHOR.get_or_init(|| {
        let unix_us = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_micros() as u64;
        (Instant::now(), unix_us)
    })
}

/// `at`, in microseconds since the Unix epoch - truncated, so two instants
/// a fraction of a microsecond apart may share a value.
pub fn unix_us(at: Instant) -> u64 {
    let (anchor_at, anchor_us) = anchor();
    match at.checked_duration_since(anchor_at) {
        Some(after) => anchor_us + after.as_micros() as u64,
        None => anchor_us.saturating_sub(anchor_at.duration_since(at).as_micros() as u64),
    }
}

/// Now, in microseconds since the Unix epoch.
pub fn now_unix_us() -> u64 {
    unix_us(Instant::now())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn instants_keep_their_spacing() {
        let at = Instant::now();
        let later = at + Duration::from_micros(1234);
        assert!((1233..=1234).contains(&(unix_us(later) - unix_us(at))));
        assert!(unix_us(at) > 1_600_000_000_000_000);
    }
}
