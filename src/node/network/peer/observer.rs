//! Shared reservation for new observer dials only. No tokens accrue while idle.
use super::*;
use std::hash::{BuildHasher, RandomState};

#[derive(Default)]
pub(super) struct Pace {
    last_start: Option<Instant>,
    last_busy: Option<Instant>,
    jitter: RandomState,
    starts: u64,
    limited: u64,
    unavailable: u64,
}
impl Pace {
    fn reserve(&mut self, at: Instant, subnets: usize) -> bool {
        let busy = self
            .last_busy
            .is_some_and(|t| at.saturating_duration_since(t) < Duration::from_secs(120));
        // Slow expansion only with ample recent subnet diversity. Falling
        // diversity releases this delay without clearing endpoint cooldowns.
        let interval = match (subnets, busy) {
            (0..=7, _) => Duration::from_millis(500),
            (8..=11, false) => Duration::from_secs(2),
            (8..=11, true) => Duration::from_secs(15),
            (_, false) => Duration::from_secs(5),
            (_, true) => Duration::from_secs(30),
        };
        if self
            .last_start
            .is_some_and(|t| at.saturating_duration_since(t) < interval)
        {
            return false;
        }
        self.last_start = Some(at);
        self.starts = self.starts.saturating_add(1);
        true
    }
    pub(super) fn busy(&mut self, at: Instant, rate_limited: bool, streak: &mut u8) -> Duration {
        self.last_busy = Some(at);
        let count = if rate_limited {
            &mut self.limited
        } else {
            &mut self.unavailable
        };
        *count = count.saturating_add(1);
        let base = (30_000u64 << (*streak).min(4)).min(300_000);
        *streak = streak.saturating_add(1).min(4);
        let jitter = self.jitter.hash_one((at, self.starts)) % (base / 10);
        Duration::from_millis((base + jitter).min(300_000))
    }
    pub(super) fn summary(&self) -> String {
        format!(
            "{} observer dial reservations, {} HTTP 429, {} HTTP 503",
            self.starts, self.limited, self.unavailable
        )
    }
}

impl Book {
    pub fn reserve_observer(&mut self, seeds: &[SocketAddr], at: Instant) -> bool {
        // An unavailable route must not consume the shared opportunity.
        seeds
            .iter()
            .any(|a| self.quality.get(a).is_none_or(|q| q.retry <= at))
            && self.observer.reserve(at, self.diversity_at(at))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_pressure_slows_expansion_and_expires() {
        let mut pace = Pace::default();
        let at = Instant::now();
        let t = |ms| at + Duration::from_millis(ms);
        assert!(pace.reserve(at, 0));
        assert!(!pace.reserve(t(499), 0));
        assert!(pace.reserve(t(500), 7));
        assert!(!pace.reserve(t(2499), 8));
        assert!(pace.reserve(t(2500), 8));
        assert!(!pace.reserve(t(7499), 12));
        assert!(pace.reserve(t(7500), 12));
        pace.busy(t(7500), false, &mut 0);
        assert!(!pace.reserve(t(22499), 11));
        assert!(pace.reserve(t(22500), 11));
        assert!(!pace.reserve(t(52499), 12));
        assert!(pace.reserve(t(52500), 12));
        assert!(pace.reserve(t(53000), 1));
        assert!(pace.reserve(t(125000), 12));
        assert!(pace.reserve(t(130000), 12));
        assert!(!pace.reserve(t(130000), 12));
    }
    #[test]
    fn busy_cooldown_is_per_endpoint_and_success_resets_the_streak() {
        let mut b = Book::default();
        let [a, other] = ["192.0.2.1:1", "192.0.2.2:1"].map(|a| a.parse().unwrap());
        for (status, min) in [
            (429, 30),
            (503, 60),
            (503, 120),
            (503, 240),
            (503, 300),
            (503, 300),
        ] {
            let start = Instant::now();
            let err: Box<dyn std::error::Error> = format!("upgrade rejected HTTP {status}").into();
            b.result(a, Role::Observer, Some(err.as_ref()), Duration::ZERO);
            let until = b.quality[&a].retry;
            assert!(until >= start + Duration::from_secs(min));
            assert!(until <= Instant::now() + Duration::from_secs(300));
        }
        let t = Instant::now();
        assert!(!b.reserve_observer(&[a], t));
        assert!(b.reserve_observer(&[other], t));
        assert!(!b.reserve_observer(&[other], t));
        assert!(b.failure_summary().contains("1 HTTP 429, 5 HTTP 503"));
        b.result(a, Role::Observer, None, Duration::from_secs(57));
        assert_eq!(b.quality[&a].observer_busy, 0);
        assert!(!b.reserve_observer(&[a], t + Duration::from_secs(1)));
        assert_eq!(b.live_route(&[other], 0, 99, None, None), Some(0));
    }
    #[test]
    fn sustained_busy_limits_all_competing_observers_together() {
        let mut pace = Pace::default();
        let start = Instant::now();
        let mut streaks = [0; 8];
        for i in 0..480 {
            let now = start + Duration::from_millis(500 * i);
            for streak in &mut streaks {
                if pace.reserve(now, 12) {
                    pace.busy(now, false, streak);
                }
            }
        }
        assert_eq!(pace.starts, 8);
        assert_eq!(pace.unavailable, 8);
    }

    #[test]
    fn stale_diversity_cannot_hold_back_recovery() {
        let mut b = Book::default();
        let at = Instant::now();
        for i in 0..12 {
            b.seen.insert(SocketAddr::from(([192, 0, i, 1], 1)), at);
        }
        let seeds = [SocketAddr::from(([192, 0, 2, 5], 1))];
        assert!(b.reserve_observer(&seeds, at));
        b.observer.busy(at, true, &mut 0);
        assert!(!b.reserve_observer(&seeds, at + Duration::from_secs(19)));
        assert!(b.reserve_observer(&seeds, at + Duration::from_secs(20)));
    }
}
