// One provider-wide clock. All starts, including retries, consume the same budget.
// Successful responses permit recovery, never discovery of a higher allowance.
use super::*;
use std::hash::{BuildHasher, RandomState};

const MAX_BYTES: u64 = 1 << 20;
const STEP: u64 = MAX_BYTES / 8;

pub(super) struct Budget {
    clean: u8,
    stable: u8,
    baseline: Option<Duration>,
    pub(super) interval: Duration,
    pub(super) bytes: u64,
    pub(super) next: Instant,
    pub(super) failures: u32,
    pub(super) disabled: bool,
    jitter: RandomState,
}
impl Budget {
    pub(super) fn new(t: Instant) -> Self {
        Self {
            clean: 0,
            stable: 0,
            baseline: None,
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
    // Compare only complete 4 MiB transfers. Never infer available capacity
    // from metadata or from one unexpectedly slow response.
    pub(super) fn range_sample(&mut self, elapsed: Duration) {
        let old = self.baseline.unwrap_or(elapsed);
        if elapsed > old + old / 2 + Duration::from_millis(250) {
            self.slow_down();
            return;
        }
        self.stable = if elapsed.abs_diff(old) <= old / 5 {
            self.stable.saturating_add(1)
        } else {
            0
        };
        self.baseline = Some((old * 3 + elapsed) / 4);
    }
    pub(super) fn width(&self) -> usize {
        if self.disabled {
            return 0;
        }
        if self.stable >= 4
            && self.bytes == MAX_BYTES
            && self.baseline.is_some_and(|d| {
                (Duration::from_millis(4250)..=Duration::from_secs(8)).contains(&d)
            })
        {
            2
        } else {
            1
        }
    }
    pub(super) fn serial(&mut self) {
        self.baseline = None;
        self.stable = 0;
    }
    fn slow_down(&mut self) {
        self.serial();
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
    fn only_stable_bandwidth_limited_ranges_open_a_second_slot() {
        let t = Instant::now();
        let mut b = Budget::new(t);
        for _ in 0..8 {
            b.range_sample(Duration::from_millis(200));
        }
        assert_eq!(b.width(), 1);
        b.range_sample(Duration::from_secs(6));
        assert_eq!(b.width(), 1);
        assert_eq!(b.bytes, MAX_BYTES / 2);
        for _ in 0..16 {
            b.success();
        }
        for _ in 0..3 {
            b.range_sample(Duration::from_secs(5));
        }
        assert_eq!(b.width(), 1);
        b.range_sample(Duration::from_secs(5));
        assert_eq!(b.width(), 2);
        b.failed(t, Some(30), false);
        assert_eq!(b.width(), 1);
    }
    #[test]
    fn repeated_failures_and_denial() {
        let t = Instant::now();
        let mut b = Budget::new(t);
        for _ in 0..12 {
            b.failed(t, None, false);
        }
        assert_eq!(b.interval.as_millis(), 8000);
        assert_eq!(b.bytes, STEP);
        b.failed(t, None, true);
        assert!(b.disabled);
        assert!(!b.reserve(t + Duration::from_secs(3600)));
    }
}
