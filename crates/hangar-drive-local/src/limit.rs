//! A token bucket for a route of the local server (ADR 0003, section 2, security review of 3d and
//! N-4). The server has one token per run, so one bucket per route is the limit "per token": a
//! same-user process that holds the token cannot keep the engine busy with requests of 256 paths
//! each, nor with status requests that look at the disk.

use std::sync::Mutex;
use std::time::Instant;

use crate::lock;

/// Requests that may come at once.
pub const BURST: u32 = 30;
/// Requests per second that are allowed on average: Hangar Note asks per visible page of notes
/// and after an event, far below this.
pub const PER_SECOND: u32 = 10;

/// The bucket.
#[derive(Debug)]
pub(crate) struct RateLimit {
    state: Mutex<(f64, Instant)>,
}

impl RateLimit {
    /// A full bucket.
    pub(crate) fn new() -> Self {
        Self {
            state: Mutex::new((f64::from(BURST), Instant::now())),
        }
    }

    /// Takes one request from the bucket; `false` when it is empty.
    pub(crate) fn allow(&self) -> bool {
        self.allow_at(Instant::now())
    }

    fn allow_at(&self, now: Instant) -> bool {
        let mut state = lock(&self.state);
        let (tokens, last) = *state;
        let earned = now.saturating_duration_since(last).as_secs_f64() * f64::from(PER_SECOND);
        let tokens = (tokens + earned).min(f64::from(BURST));
        if tokens >= 1.0 {
            *state = (tokens - 1.0, now);
            true
        } else {
            *state = (tokens, now);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn a_burst_passes_then_the_rate_holds() {
        let limit = RateLimit::new();
        let start = Instant::now();
        let passed = (0..BURST + 10).filter(|_| limit.allow_at(start)).count();
        assert_eq!(passed, BURST as usize);
        assert!(!limit.allow_at(start + Duration::from_millis(50)));
        // 200 ms earn two requests.
        let later = start + Duration::from_millis(250);
        assert!(limit.allow_at(later));
        assert!(limit.allow_at(later));
        assert!(!limit.allow_at(later));
        // The bucket never holds more than the burst, however long it rests.
        let rested = later + Duration::from_secs(3600);
        let passed = (0..BURST + 10).filter(|_| limit.allow_at(rested)).count();
        assert_eq!(passed, BURST as usize);
    }
}
