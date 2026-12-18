//! Ephemeral observations only. No peer addresses, keys or input to vote selection.
use crate::{anchor, log};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Status,
    Validation,
}

#[derive(Clone, Copy)]
pub struct Hint {
    pub seq: u32,
    pub slot: u64,
    pub signer_resolved: Option<bool>,
    pub at: Instant,
}

#[derive(Default)]
struct Samples {
    last: Option<Hint>,
    logged: Option<Instant>,
    count: u64,
}

#[derive(Default)]
pub struct Hints {
    next_slot: u64,
    status: Samples,
    validation: Samples,
    low_status: Samples,
    low_validation: Samples,
    low_resolved: u64,
}

impl Hints {
    // One process-local number per TLS connection, including across window renewals.
    pub fn new_slot(&mut self) -> u64 {
        self.next_slot = self.next_slot.saturating_add(1);
        self.next_slot
    }

    // Return a rate-limited message for the caller to log outside the collector lock.
    pub fn record(&mut self, source: Source, hint: Hint) -> Option<Notice> {
        let low = hint.seq < anchor::HEIGHT;
        let samples = match (source, low) {
            (Source::Status, false) => &mut self.status,
            (Source::Validation, false) => &mut self.validation,
            (Source::Status, true) => &mut self.low_status,
            (Source::Validation, true) => {
                if hint.signer_resolved == Some(true) {
                    self.low_resolved = self.low_resolved.saturating_add(1);
                }
                &mut self.low_validation
            }
        };
        samples.count = samples.count.saturating_add(1);
        samples.last = Some(hint);
        let interval = Duration::from_secs(if low { 30 } else { 2 });
        if samples
            .logged
            .is_some_and(|t| hint.at.saturating_duration_since(t) < interval)
        {
            return None;
        }
        samples.logged = Some(hint.at);
        Some(Notice { source, hint, low })
    }

    pub fn recent(&self, now: Instant) -> impl Iterator<Item = (&'static str, Hint)> {
        [
            ("status", &self.status),
            ("validation", &self.validation),
            ("below_fingerprint_status", &self.low_status),
            ("below_fingerprint_validation", &self.low_validation),
        ]
        .into_iter()
        .filter_map(move |(name, samples)| {
            let hint = samples.last?;
            (now.saturating_duration_since(hint.at) < Duration::from_secs(60))
                .then_some((name, hint))
        })
    }

    pub fn latest(&self, now: Instant) -> Option<u32> {
        self.recent(now)
            .map(|(_, h)| h)
            .filter(|h| h.seq >= anchor::HEIGHT)
            .max_by_key(|h| h.at)
            .map(|h| h.seq)
    }

    pub fn below_fingerprint_counts(&self) -> (u64, u64, u64) {
        (
            self.low_status.count,
            self.low_validation.count,
            self.low_resolved,
        )
    }
}

pub struct Notice {
    source: Source,
    hint: Hint,
    low: bool,
}

impl Notice {
    pub fn log(self, log: log::Log) {
        let level = if self.low {
            log::Level::Info
        } else {
            log::Level::Trace
        };
        let source = match self.source {
            Source::Status => "peer status",
            Source::Validation => "relayed validation",
        };
        let below = if self.low {
            " below Mainnet fingerprint"
        } else {
            ""
        };
        let signer = match self.hint.signer_resolved {
            Some(true) => ", signer resolved",
            Some(false) => ", signer unresolved",
            None => "",
        };
        log.event(
            level,
            "Overlay",
            format_args!(
                "Session slot {} observed {source} for ledger {}{below}{signer} (unanchored)",
                self.hint.slot, self.hint.seq
            ),
        );
    }
}

#[test]
fn independent_expiry_and_log_limits() {
    let mut hints = Hints::default();
    let start = Instant::now();
    let sample = |seq, secs| Hint {
        seq,
        slot: 1,
        at: start + Duration::from_secs(secs),
        signer_resolved: None,
    };
    assert!(
        hints
            .record(Source::Status, sample(109_037_056, 0))
            .is_some()
    );
    assert!(hints.record(Source::Status, sample(583_130, 1)).is_some());
    assert!(hints.record(Source::Status, sample(583_131, 30)).is_none());
    assert_eq!(
        hints.latest(start + Duration::from_secs(59)),
        Some(109_037_056)
    );
    assert!(hints.record(Source::Status, sample(583_132, 31)).is_some());
    let later = start + Duration::from_secs(60);
    assert_eq!(hints.latest(later), None);
    assert_eq!(hints.recent(later).next().unwrap().1.seq, 583_132);
    assert_eq!(hints.recent(start + Duration::from_secs(91)).count(), 0);
    assert_eq!(hints.below_fingerprint_counts(), (3, 0, 0));
}
