// One provider-wide clock. All starts, including retries, consume the same budget.
// Successful responses permit recovery, never discovery of a higher allowance.
use super::*;
use std::hash::{BuildHasher, RandomState};

const MAX_BYTES: u64 = 1 << 20;
const STEP: u64 = MAX_BYTES / 8;

pub(super) struct Budget {
    clean: u8,
    interval: Duration,
    bytes: u64,
    pub(super) next: Instant,
    pub(super) failures: u32,
    pub(super) disabled: bool,
    jitter: RandomState,
}
impl Budget {
    pub(super) fn new(t: Instant) -> Self {
        Self {
            clean: 0,
            interval: Duration::from_secs(1),
            bytes: MAX_BYTES,
            next: t,
            failures: 0,
            disabled: false,
            jitter: RandomState::new(),
        }
    }
    pub(super) fn reserve(&mut self, t: Instant) -> bool {
        if self.disabled || t < self.next {
            return false;
        }
        self.next = t + self.interval;
        true
    }
    // Pay the byte debt before another start. Idle time never earns credit.
    pub(super) fn charge(&mut self, start: Instant, len: usize) {
        let ns = (len as u64)
            .saturating_mul(1_000_000_000)
            .div_ceil(self.bytes);
        if let Some(due) = start.checked_add(Duration::from_nanos(ns)) {
            self.next = self.next.max(due)
        } else {
            self.disabled = true
        }
    }
    pub(super) fn failed(&mut self, t: Instant, retry: Option<u64>, permanent: bool) {
        self.slow_down();
        self.failures = (self.failures + 1).min(8);
        let delay =
            Duration::from_millis((1000u64 << self.failures) + self.jitter.hash_one(t) % 1000);
        self.disabled |= permanent;
        if let Some(next) = t.checked_add(delay.max(Duration::from_secs(retry.unwrap_or(0)))) {
            self.next = self.next.max(next)
        } else {
            self.disabled = true
        }
    }

    fn rate(&mut self, bytes: u64) {
        self.bytes = bytes.clamp(STEP, MAX_BYTES);
        // One request per MiB of budget, rounded toward a longer wait.
        self.interval = Duration::from_nanos((1_000_000_000 * MAX_BYTES).div_ceil(self.bytes));
    }
    fn slow_down(&mut self) {
        self.clean = 0;
        self.rate(self.bytes / 2);
    }
    pub(super) fn success(&mut self) {
        self.failures = 0;
        self.clean += 1;
        if self.clean == 4 {
            self.clean = 0;
            self.rate(self.bytes + STEP);
        }
    }
    pub(super) fn report(&self, stats: &Acquisition) {
        stats.xrpla_interval_ms.store(
            if self.disabled {
                0
            } else {
                self.interval.as_millis() as u64
            },
            Relaxed,
        );
        stats
            .xrpla_bytes_per_second
            .store(if self.disabled { 0 } else { self.bytes }, Relaxed);
    }
    #[cfg(test)]
    pub(super) fn mock_capacity(&mut self) {
        self.interval = Duration::from_nanos(1_000_000_000u64.div_ceil(15));
        self.bytes = 64 << 20;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_and_clean_recovery_preserve_debt() {
        let start = Instant::now();
        let mut b = Budget::new(start);
        assert!(b.reserve(start));
        b.charge(start, 4 << 20);
        b.failed(start, Some(20), false);
        assert_eq!(b.bytes, MAX_BYTES / 2);
        assert_eq!(b.interval, Duration::from_secs(2));
        assert!(!b.reserve(start + Duration::from_secs(19)));
        let again = start + Duration::from_secs(20);
        assert!(b.reserve(again));
        b.charge(again, 4 << 20);
        for _ in 0..3 {
            b.success();
        }
        assert_eq!(b.bytes, MAX_BYTES / 2);
        b.success();
        assert_eq!(b.bytes, MAX_BYTES / 2 + STEP);
        assert!(!b.reserve(again + Duration::from_secs(7)));
        assert!(b.reserve(again + Duration::from_secs(8)));
        for _ in 0..100 {
            b.success();
        }
        assert_eq!(b.bytes, MAX_BYTES);
        assert_eq!(b.interval, Duration::from_secs(1));
        // No bursts after a long pause.
        let idle = again + Duration::from_secs(120);
        assert!(b.reserve(idle));
        assert!(!b.reserve(idle + Duration::from_millis(999)));
    }

    #[test]
    fn repeated_failures_and_denial() {
        let t = Instant::now();
        let mut b = Budget::new(t);
        let stats = Acquisition::default();
        for _ in 0..12 {
            b.failed(t, None, false);
        }
        b.report(&stats);
        assert_eq!(stats.xrpla_interval_ms.load(Relaxed), 8000);
        assert_eq!(stats.xrpla_bytes_per_second.load(Relaxed), STEP);
        b.failed(t, None, true);
        b.report(&stats);
        assert_eq!(stats.xrpla_bytes_per_second.load(Relaxed), 0);
        assert!(!b.reserve(t + Duration::from_secs(3600)));
    }
}
