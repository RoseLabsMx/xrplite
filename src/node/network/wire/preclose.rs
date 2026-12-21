//! Passive TMTransaction hints seen on the idle writer. Only the owned
//! allocation is reusable. A closed ledger must still supply every byte.
use super::{Arc, Duration, Fields, Instant, Relaxed, Traffic};
use std::collections::BTreeSet;

const LIMIT: usize = 1024;
const MAX_BYTES: usize = 2 << 20;
const MAX_FRAME: usize = 16 << 10;

pub struct Preclose {
    start: Instant,
    remaining: usize,
    entries: BTreeSet<Vec<u8>>,
    traffic: Arc<Traffic>,
}
impl Preclose {
    pub fn new(start: Instant, traffic: Arc<Traffic>) -> Self {
        Self {
            start,
            remaining: MAX_BYTES,
            entries: BTreeSet::new(),
            traffic,
        }
    }
    pub fn expired(&self, now: Instant) -> bool {
        now.saturating_duration_since(self.start) >= Duration::from_secs(8)
    }
    pub fn observe(&mut self, frame: &[u8]) {
        if frame.len() > MAX_FRAME || self.entries.len() >= LIMIT {
            return;
        }
        // Optional frame hints never cause a protocol failure. Use only
        // tsNEW and tsCURRENT and ignore deferred or ambiguous messages.
        let Ok(f) = Fields::parse(frame, &[2, 3, 4], &[1], 0) else {
            return;
        };
        if !matches!(f.num(2), Ok(Some(1 | 2))) || !matches!(f.num(4), Ok(None | Some(0))) {
            return;
        }
        if let Ok(tx) = f.get(1)
            && !tx.is_empty()
            && tx.len() <= self.remaining
            && !self.entries.contains(tx)
        {
            self.entries.insert(tx.to_vec());
            self.remaining -= tx.len();
            self.traffic.preclose_seen.fetch_add(1, Relaxed);
        }
    }
    pub fn take(&mut self, tx: &[u8]) -> Option<Vec<u8>> {
        if self.expired(Instant::now()) {
            return None;
        }
        let owned = self.entries.take(tx)?;
        self.traffic.preclose_hit.fetch_add(1, Relaxed);
        self.traffic
            .preclose_saved
            .fetch_add(owned.len() as u64, Relaxed);
        Some(owned)
    }
}

#[test]
fn only_exact_recent_allocations_are_reused_once() {
    let traffic = Arc::new(Traffic::default());
    let now = Instant::now();
    let mut pool = Preclose::new(now, traffic.clone());
    let valid = [10, 2, 1, 2, 16, 2];
    for bad in [
        &valid[..5],
        &[10, 2, 1, 2, 16, 3],
        &[10, 2, 1, 2, 16, 2, 32, 1],
        &[10, 2, 1, 2, 16, 2, 16, 1],
    ] {
        pool.observe(bad);
    }
    assert!(pool.entries.is_empty());
    pool.observe(&valid);
    pool.observe(&valid);
    assert_eq!(pool.remaining, MAX_BYTES - 2);
    assert!(pool.take(&[1, 3]).is_none());
    assert_eq!(pool.take(&[1, 2]), Some(vec![1, 2]));
    assert!(pool.take(&[1, 2]).is_none());
    assert!(pool.expired(now + Duration::from_secs(8)));
    assert_eq!(traffic.preclose_seen.load(Relaxed), 1);
    assert_eq!(traffic.preclose_saved.load(Relaxed), 2);
    pool.remaining = 1;
    pool.observe(&valid);
    assert!(pool.entries.is_empty());
}
