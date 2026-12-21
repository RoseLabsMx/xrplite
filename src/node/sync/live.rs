//! In-memory, locally observed evidence. No completeness guarantee.
use crate::*;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use xrplite::{
    LedgerHash,
    evidence::{Error, History, Manifest, PublicKey, Validation},
    quorum::required_votes,
};
pub type Shared = Arc<Mutex<Collector>>;
struct Round {
    by_master: BTreeMap<PublicKey, (Validation, u32)>,
    announced: Option<(LedgerHash, Instant)>,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Tuning {
    pub observer_batches: bool,
    pub direct_wait: bool,
    pub deep_live: bool,
    pub idle_proofs: bool,
    pub early_header: bool,
    pub early_body: bool,
    pub preclose_cache: bool,
}
impl Tuning {
    pub const LOW_LATENCY: Self = Self {
        direct_wait: true,
        deep_live: true,
        idle_proofs: true,
        early_header: true,
        early_body: true,
        observer_batches: false,
        preclose_cache: false,
    };
}
pub struct Collector {
    pub tuning: Tuning,
    pub history: History,
    rounds: BTreeMap<u32, Round>,
    writer: Option<std::sync::mpsc::SyncSender<()>>,
    pub peers: peer::Book,
    pub hints: telemetry::hints::Hints,
    pub traffic: Arc<wire::Traffic>,
    pub journal: Option<journal::Journal>,
    manifests: BTreeMap<PublicKey, Manifest>,
    lists: [Option<[u8; 32]>; 2],
    pub freshness: u32,
    pub last_refresh: Option<u32>,
    clock: Option<(Instant, u32)>,
    pub clock_resets: u64,
    clock_issue: Option<&'static str>,
    pub last_event: u32,
    pub blocked: bool,
    excluded: std::collections::BTreeSet<PublicKey>,
    conflicts: BTreeMap<u32, std::collections::BTreeSet<PublicKey>>,
    pub refreshed: bool,
    threshold: usize,
    floor: usize,
    pub(crate) log: log::Log,
}
impl Collector {
    pub fn new(history: History, threshold: usize, floor: usize, log: log::Log) -> Self {
        Self {
            history,
            rounds: BTreeMap::new(),
            tuning: Tuning::default(),
            writer: None,
            peers: Default::default(),
            hints: Default::default(),
            traffic: Default::default(),
            journal: None,
            manifests: Default::default(),
            lists: [None, None],
            freshness: 900,
            last_refresh: None,
            clock: None,
            clock_resets: 0,
            clock_issue: None,
            last_event: 0,
            blocked: false,
            excluded: Default::default(),
            conflicts: Default::default(),
            refreshed: false,
            threshold,
            floor,
            log,
        }
    }
    pub fn quarantine(&mut self) {
        if !self.blocked {
            self.log.event(
                log::Level::Error,
                "Validations",
                format_args!("Local evidence quarantined"),
            );
        }
        self.blocked = true;
    }
    pub fn record(&mut self, tag: u8, at: u32, raw: &[u8]) -> Result<()> {
        require(at >= self.last_event, "clock regression")?;
        if let Some(j) = &mut self.journal {
            let mut event = vec![tag];
            event.extend(at.to_be_bytes());
            event.extend(raw);
            if let Err(e) = j.append(&event) {
                self.quarantine();
                return Err(e);
            }
        }
        self.last_event = at;
        Ok(())
    }
    pub fn receive_manifest(&mut self, m: &Manifest, at: u32, raw: &[u8]) -> Result<()> {
        if self.manifests.get(&m.master()) == Some(m) {
            return Ok(());
        }
        let mut h = self.history.clone();
        match h.apply_manifest(m, at) {
            Err(Error::Untrusted | Error::Stale | Error::Revoked) => return Ok(()),
            _ => self.record(1, at, raw)?,
        }
        self.manifest(m, at);
        if !self.blocked {
            self.manifests.insert(m.master(), m.clone());
        }
        Ok(())
    }
    pub fn receive_vote(&mut self, v: Validation, seen: u32, raw: &[u8]) -> Result<()> {
        self.receive_group([(v, raw)], seen)
    }
    pub fn receive_group<'a>(
        &mut self,
        votes: impl IntoIterator<Item = (Validation, &'a [u8])>,
        seen: u32,
    ) -> Result<()> {
        use std::sync::atomic::Ordering::Relaxed;
        require(!self.blocked, "collector halted")?;
        let mut unique = std::collections::BTreeSet::new();
        let mut admitted = Vec::new();
        for (v, raw) in votes {
            let Ok(master) = self.history.resolve(&v, seen, seen) else {
                continue;
            };
            let seq = v.sequence();
            if self
                .rounds
                .get(&seq)
                .and_then(|r| r.by_master.get(&master))
                .is_some_and(|(old, _)| old.ledger_hash() == v.ledger_hash())
                || self
                    .conflicts
                    .get(&seq)
                    .is_some_and(|s| s.contains(&master))
                || (v.signing_time() <= seen
                    && v.current(seen, seen)
                    && !unique.insert((master, seq, *v.ledger_hash().as_bytes())))
            {
                continue;
            }
            admitted.push((v, raw));
        }
        if admitted.is_empty() {
            return Ok(());
        }
        if seen < self.last_event {
            self.quarantine();
            return Err("vote clock regression".into());
        }
        if let Some(j) = &mut self.journal {
            let start = Instant::now();
            let events: Vec<_> = admitted
                .iter()
                .map(|(_, raw)| {
                    let mut frame = vec![2];
                    frame.extend(seen.to_be_bytes());
                    frame.extend_from_slice(raw);
                    frame
                })
                .collect();
            let frames: Vec<_> = events.iter().map(Vec::as_slice).collect();
            if let Err(e) = j.append_group(&frames) {
                self.quarantine();
                return Err(e);
            }
            let stats = &self.traffic.acquisition;
            stats
                .vote_write_us
                .fetch_add(start.elapsed().as_micros() as u64, Relaxed);
            stats.vote_groups.fetch_add(1, Relaxed);
            stats.vote_writes.fetch_add(events.len() as u64, Relaxed);
        }
        self.last_event = seen;
        for (v, _) in admitted {
            self.vote(v, seen)
        }
        Ok(())
    }
    pub fn list(&mut self, i: usize, at: u32, raw: &[u8]) -> Result<()> {
        let pin = policy::PINS.get(i).ok_or("publisher index")?.parse()?;
        let lists = xrplite::evidence::SignedList::verify(raw, pin)?;
        let active = lists
            .iter()
            .rev()
            .find(|l| l.effective() <= at)
            .ok_or("no active list")?;
        let digest = sha2::Sha256::new()
            .chain_update(active.sequence().to_be_bytes())
            .chain_update(raw)
            .finalize()
            .into();
        if self.lists[i] != Some(digest) {
            self.record(3 + i as u8, at, raw)?;
            match self.history.apply(active, at) {
                Ok(()) => self.lists[i] = Some(digest),
                Err(Error::Stale | Error::Expired) => {
                    // Replay terminal revocations carried by rejected signed
                    // lists. Require a new refresh before making decisions.
                    self.refreshed = false;
                    require(self.journal.is_none(), "stale publisher update")?;
                }
                Err(e) => {
                    self.quarantine();
                    return Err(e.into());
                }
            }
        }
        Ok(())
    }
    pub fn refreshed_at(&mut self, at: u32) -> Result<()> {
        self.record(5, at, &[])?;
        self.last_refresh = Some(at);
        self.refreshed = true;
        self.clock_issue = None;
        Ok(())
    }
    pub fn finish_refresh(&mut self, started_with: u64, at: u32) -> Result<bool> {
        // Both publishers must have been checked after the last clock fault.
        if self.clock_resets != started_with {
            return Ok(false);
        }
        self.refreshed_at(at)?;
        Ok(true)
    }
    pub fn list_wait_reason(&self, at: u32) -> Option<&'static str> {
        if self.blocked {
            return Some("quarantined");
        }
        if !self.refreshed {
            return Some(self.clock_issue.unwrap_or("refresh_required"));
        }
        let Some(age) = self.last_refresh.and_then(|t| at.checked_sub(t)) else {
            return Some("refresh_time_invalid");
        };
        if age > self.freshness {
            return Some("refresh_stale");
        }
        self.history
            .current_signers(at.saturating_add(2), self.threshold)
            .err()
            .map(|_| "roster_unavailable")
    }
    pub fn healthy(&self, at: u32) -> bool {
        self.list_wait_reason(at).is_none()
    }
    // Observe local time independently of acquisition. A successful sample can
    // never restore trust. Only a complete publisher refresh may do that.
    pub(super) fn observe_clock(&mut self, at: u32, t: Instant) -> Result<()> {
        let issue = if at < self.last_event {
            Some("clock_regression")
        } else if let Some((prev, wall)) = self.clock {
            let elapsed = t.duration_since(prev).as_secs();
            if elapsed > 20 {
                Some("clock_gap")
            } else if wall
                .checked_add(elapsed as u32)
                .is_none_or(|expected| expected.abs_diff(at) > 2)
            {
                Some("clock_drift")
            } else {
                None
            }
        } else {
            None
        };
        if let Some(reason) = issue {
            self.refreshed = false;
            self.clock = None;
            self.clock_resets = self.clock_resets.saturating_add(1);
            self.record(6, at.max(self.last_event), &[])?;
            if self.clock_issue.replace(reason) != Some(reason) {
                self.log.event(
                    log::Level::Warn,
                    "ValidatorList",
                    format_args!(
                        "Clock check failed ({reason}). A complete publisher refresh is required"
                    ),
                );
            }
        } else if self
            .clock
            .is_none_or(|(prev, _)| t.duration_since(prev).as_secs() >= 10)
        {
            self.clock = Some((t, at));
        }
        Ok(())
    }
    pub fn tick(&mut self, at: u32) -> Result<bool> {
        self.observe_clock(at, Instant::now())?;
        Ok(self.healthy(at) && self.peers.diversity() >= 2)
    }
    pub fn manifest(&mut self, m: &Manifest, at: u32) {
        match self.history.apply_manifest(m, at) {
            Ok(()) | Err(Error::Untrusted | Error::Stale | Error::Revoked) => (),
            _ => self.quarantine(),
        }
    }
    // One pending hint at most. Never wait for the writer while holding
    // the collector lock. Receipt carries no ledger or trust information.
    pub fn subscribe_writer(&mut self) -> std::sync::mpsc::Receiver<()> {
        let (send, recv) = std::sync::mpsc::sync_channel(1);
        self.writer = Some(send);
        recv
    }
    pub fn announced(&self, seq: u32, hash: LedgerHash) -> Option<Instant> {
        let (supported, at) = self.rounds.get(&seq)?.announced?;
        (supported == hash).then_some(at)
    }
    pub fn vote(&mut self, v: Validation, seen: u32) {
        if self.blocked || v.signing_time() > seen || !v.current(seen, seen) {
            return;
        }
        let Ok(master) = self.history.resolve(&v, seen, seen) else {
            return;
        };
        let seq = v.sequence();
        self.rounds
            .retain(|_, r| r.by_master.values().any(|(v, _)| v.current(seen, seen)));
        self.conflicts.retain(|n, _| self.rounds.contains_key(n));
        if self.rounds.len() >= 128 && !self.rounds.contains_key(&seq) {
            return self.quarantine();
        }
        let r = self.rounds.entry(seq).or_insert_with(|| Round {
            by_master: BTreeMap::new(),
            announced: None,
        });
        if let Some((prior, _)) = r.by_master.get(&master) {
            if prior.ledger_hash() != v.ledger_hash() {
                self.excluded.insert(master);
                let count = self.conflicts.entry(seq).or_default();
                count.insert(master);
                self.log.event(
                    log::Level::Warn,
                    "Validations",
                    format_args!("Quarantined equivocating master at {seq}"),
                );
                // At least 2q - n masters would have to equivocate for two
                // quorums. Halt even before both full certificates arrive.
                let n = self
                    .history
                    .current_signers(seen, self.threshold)
                    .map_or(0, |s| s.len());
                let min = self.floor.max(required_votes(n, 0).unwrap_or(n));
                if count.len() >= min.saturating_mul(2).saturating_sub(n).max(1)
                    || self.excluded.len() > 2048
                {
                    self.quarantine();
                }
            }
            return;
        }
        let hash = v.ledger_hash();
        r.by_master.insert(master, (v, seen));
        let pending = r.announced.is_none() && r.by_master.len() >= self.floor;
        if pending && let Some((count, required)) = self.support(seq, hash, seen) {
            let observed = Instant::now();
            self.log.event(
                log::Level::Debug,
                "Validations",
                format_args!(
                    "Ledger {seq} has {count} votes, {required} required. Parent checks pending"
                ),
            );
            if let Some(round) = self.rounds.get_mut(&seq) {
                round.announced = Some((hash, observed));
                if let Some(writer) = &self.writer {
                    let _ = writer.try_send(());
                }
            }
        } else if pending
            && let Some(writer) = &self.writer
            && self.tally(seq, hash, seen, None).is_some()
        {
            // Each additional unique master can complete a reduced, parent-
            // authenticated quorum. Never announce full support at this gate.
            let _ = writer.try_send(());
        }
    }
    // Scheduling only. Recheck current eligibility instead of using stale
    // announcements or trusting a peer's advertised sequence.
    pub fn waiting(&self, after: u32, at: u32) -> usize {
        self.rounds
            .iter()
            .filter(|(n, round)| {
                if **n <= after || round.by_master.len() < self.floor {
                    return false;
                }
                let mut seen = std::collections::BTreeSet::new();
                round.by_master.values().any(|(v, _)| {
                    let hash = v.ledger_hash();
                    seen.insert(*hash.as_bytes()) && self.support(**n, hash, at).is_some()
                })
            })
            .count()
    }
    // Select only signed, current rounds. Every header, parent and tally is
    // checked again at commit, including any changes during network I/O.
    pub fn select(&self, after: u32, rounds: usize, at: u32) -> Option<Vec<(u32, LedgerHash)>> {
        for &end in self.rounds.keys().rev() {
            let Some(start) = end.checked_sub(u32::try_from(rounds.checked_sub(1)?).ok()?) else {
                continue;
            };
            if start <= after {
                break;
            }
            let batch: Option<Vec<_>> = (start..=end)
                .map(|seq| {
                    let r = self.rounds.get(&seq)?;
                    let hash = r
                        .by_master
                        .values()
                        .map(|(v, _)| v.ledger_hash())
                        .find(|h| self.support(seq, *h, at).is_some())?;
                    Some((seq, hash))
                })
                .collect();
            if batch.is_some() {
                return batch;
            }
        }
        None
    }
    // Scheduling only. Final selection always goes through successor().
    pub fn early_target(&self, after: u32, at: u32) -> Option<(u32, LedgerHash)> {
        let n = after.checked_add(1)?;
        if !self.tuning.early_header || self.conflicts.contains_key(&n) {
            return None;
        }
        self.successor(after, at, None)?.pop()
    }
    pub fn successor(
        &self,
        after: u32,
        at: u32,
        disabled: Option<&std::collections::BTreeSet<PublicKey>>,
    ) -> Option<Vec<(u32, LedgerHash)>> {
        let n = after.checked_add(1)?;
        let round = self.rounds.get(&n)?;
        let hash = round
            .by_master
            .values()
            .map(|(v, _)| v.ledger_hash())
            .find(|h| self.tally(n, *h, at, disabled).is_some())?;
        Some(vec![(n, hash)])
    }
    fn support(&self, seq: u32, hash: LedgerHash, at: u32) -> Option<(usize, usize)> {
        self.enabled(seq, hash, at, &Default::default())
    }
    pub fn enabled(
        &self,
        seq: u32,
        hash: LedgerHash,
        at: u32,
        disabled: &std::collections::BTreeSet<PublicKey>,
    ) -> Option<(usize, usize)> {
        self.tally(seq, hash, at, Some(disabled))
    }
    // None authorizes fetching the parent proofs only.
    fn tally(
        &self,
        seq: u32,
        hash: LedgerHash,
        at: u32,
        disabled: Option<&std::collections::BTreeSet<PublicKey>>,
    ) -> Option<(usize, usize)> {
        self.tally_with(seq, hash, at, disabled, |_| {})
    }
    pub fn signing_median(
        &self,
        seq: u32,
        hash: LedgerHash,
        at: u32,
        disabled: &std::collections::BTreeSet<PublicKey>,
    ) -> Option<u32> {
        let mut times = Vec::new();
        self.tally_with(seq, hash, at, Some(disabled), |t| times.push(t))?;
        median(&mut times)
    }
    fn tally_with(
        &self,
        seq: u32,
        hash: LedgerHash,
        at: u32,
        disabled: Option<&std::collections::BTreeSet<PublicKey>>,
        mut observe: impl FnMut(u32),
    ) -> Option<(usize, usize)> {
        if self.blocked || !self.refreshed {
            return None;
        }
        let r = self.rounds.get(&seq)?;
        let roster = self.history.current_signers(at, self.threshold).ok()?;
        let required = required_votes(
            roster.len(),
            roster
                .values()
                .filter(|(m, _)| disabled.is_some_and(|d| !d.contains(m)))
                .count(),
        )
        .ok()?
        .max(self.floor);
        let n = r
            .by_master
            .iter()
            .filter(|(master, (v, seen))| {
                !self.excluded.contains(*master)
                    && disabled.is_none_or(|d| !d.contains(*master))
                    && v.ledger_hash() == hash
                    && *seen <= at
                    && v.current(at, *seen)
                    && roster.get(&v.signer()).is_some_and(|(m, since)| {
                        m == *master && *since <= v.signing_time().min(*seen)
                    })
            })
            .inspect(|(_, (v, _))| observe(v.signing_time()))
            .count();
        (n >= required).then_some((n, required))
    }
}
fn median(times: &mut [u32]) -> Option<u32> {
    let last = times.len().checked_sub(1)?;
    times.sort_unstable();
    let lo = times[last / 2];
    Some(lo + (times[times.len() / 2] - lo) / 2)
}
#[test]
fn age_median() {
    assert_eq!(median(&mut []), None);
    assert_eq!(median(&mut [14, 8, 3]), Some(8));
    assert_eq!(median(&mut [u32::MAX, u32::MAX - 3]), Some(u32::MAX - 2));
}
#[test]
fn slow_acquisition_and_real_clock_faults() {
    let dir = support::Paths::new();
    let (_st, mut c) = chain::rpc_fixture(&dir);
    let start = Instant::now();
    let at = c.last_refresh.unwrap();
    let sample = |c: &mut Collector, seconds: u32| {
        c.observe_clock(at + seconds, start + Duration::from_secs(seconds.into()))
            .unwrap();
    };
    // Writer alone: two long calls, a prompt alternate and a normal retry.
    // The second call starts before the ten-second baseline advances.
    for t in [0, 2, 7, 22] {
        sample(&mut c, t);
    }
    assert_eq!(c.list_wait_reason(at + 22), Some("clock_gap"));
    assert_eq!(c.clock_resets, 1);
    assert!(!c.finish_refresh(0, at + 22).unwrap());
    sample(&mut c, 23);
    assert!(!c.healthy(at + 23));
    assert_eq!(c.last_refresh, Some(at));
    assert!(c.finish_refresh(1, at + 23).unwrap());
    // Same writer schedule, interleaved with the independent clock samples.
    for t in [0, 2, 5, 7, 10, 15, 20, 22] {
        sample(&mut c, 23 + t);
    }
    assert_eq!(c.clock_resets, 1);
    assert!(c.healthy(at + 45));
    // A true pause, drift and rollback must each suspend decisions.
    sample(&mut c, 63);
    assert!(c.healthy(at + 63)); // Exactly 20 seconds remains within the bound.
    sample(&mut c, 86);
    assert_eq!(c.list_wait_reason(at + 86), Some("clock_gap"));
    assert!(c.finish_refresh(2, at + 86).unwrap());
    sample(&mut c, 87);
    c.observe_clock(at + 95, start + Duration::from_secs(88))
        .unwrap();
    assert_eq!(c.list_wait_reason(at + 95), Some("clock_drift"));
    assert!(c.finish_refresh(3, at + 95).unwrap());
    sample(&mut c, 94);
    assert_eq!(c.list_wait_reason(at + 94), Some("clock_regression"));
    assert_eq!(c.last_event, at + 95);
    assert_eq!(c.clock_resets, 4);
}

#[test]
fn live_support_expires_and_deduplicates() {
    use crate::support::*;
    use xrplite::evidence::SignedList;
    let f = fixture();
    let pins = [f["publisher"].as_str().unwrap().parse().unwrap()];
    let mut h = History::new(&pins, 800, 1300).unwrap();
    h.apply(
        &SignedList::verify(&serde_json::to_vec(&f["listing"]).unwrap(), pins[0]).unwrap()[0],
        900,
    )
    .unwrap();
    let mut c = Collector::new(
        h,
        1,
        1,
        log::Log {
            level: log::Level::Warn,
        },
    );
    let vote = || Validation::verify(&bytes(&f["headers"][0]["vote"])).unwrap();
    let hash = vote().ledger_hash();
    assert!(c.support(42, hash, 992).is_none());
    c.refreshed = true;
    let wake = c.subscribe_writer();
    assert!(wake.try_recv().is_err());
    c.vote(vote(), 992);
    // Notification before the idle wait is preserved, duplicates coalesce.
    let observed = c.announced(42, hash).unwrap();
    c.vote(vote(), 993);
    assert_eq!(wake.try_recv(), Ok(()));
    for _ in 0..64 {
        c.vote(vote(), 993);
    }
    assert!(wake.try_recv().is_err());
    assert_eq!(c.announced(42, hash), Some(observed));
    assert_eq!(c.announced(43, hash), None);
    assert_eq!(c.support(42, hash, 993), Some((1, 1)));
    assert_eq!(c.waiting(41, 993), 1);
    assert_eq!(c.waiting(42, 993), 0);
    assert_eq!(c.waiting(41, 1200), 0);
    c.refreshed = false;
    assert_eq!(c.waiting(41, 993), 0);
    c.refreshed = true;
    assert!(c.successor(41, 993, None).is_some());
    assert!(c.early_target(41, 993).is_none());
    c.tuning.early_header = true;
    assert_eq!(c.early_target(41, 993), Some((42, hash)));
    assert!(c.early_target(41, 1200).is_none());
    c.conflicts.insert(42, Default::default());
    assert!(c.early_target(41, 993).is_none());
    c.conflicts.remove(&42);
    let disabled = c.rounds[&42].by_master.keys().copied().collect();
    assert!(c.successor(41, 993, Some(&disabled)).is_none());
    assert_eq!(c.signing_median(42, hash, 993, &disabled), None);
    assert_eq!(
        c.signing_median(42, hash, 993, &Default::default()),
        Some(vote().signing_time())
    );
    assert!(c.select(0, 2, 993).is_none());
    assert_eq!(c.select(41, 1, 993), Some(vec![(42, hash)]));
    c.refreshed = false;
    assert!(c.support(42, hash, 993).is_none());
    c.refreshed = true;
    let master = c.history.resolve(&vote(), 993, 992).unwrap();
    c.excluded.insert(master);
    assert!(c.support(42, hash, 993).is_none());
    c.excluded.clear();
    c.refreshed_at(993).unwrap();
    c.freshness = 5;
    assert!(c.healthy(995));
    assert!(!c.healthy(999));
    c.clock = Some((Instant::now(), 980));
    assert!(!c.tick(994).unwrap());
    assert!(!c.refreshed);
    c.refreshed = true;
    c.floor = 2;
    assert_eq!(c.support(42, hash, 993), None);
    c.floor = 1;
    assert_eq!(c.support(42, hash, 1200), None);
}

#[test]
fn grouped_conflicts_survive_replay() {
    use crate::support::*;
    use std::sync::atomic::Ordering::Relaxed;
    let f: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/policy.json")).unwrap();
    let pins: Vec<PublicKey> = f["publishers"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p.as_str().unwrap().parse().unwrap())
        .collect();
    let mut h = History::new(&pins, 800, 1300).unwrap();
    for (i, &pin) in pins.iter().enumerate() {
        h.apply(
            &xrplite::evidence::SignedList::verify(
                &serde_json::to_vec(&f["lists"][i]).unwrap(),
                pin,
            )
            .unwrap()[0],
            900,
        )
        .unwrap();
    }
    let make = || {
        Collector::new(
            h.clone(),
            1,
            1,
            log::Log {
                level: log::Level::Error,
            },
        )
    };
    let d = Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let mut c = make();
    c.journal = Some(journal::Journal::open(&p, |_| Ok(())).unwrap());
    let a = bytes(&f["child"]["votes"][1]);
    let b = bytes(&f["fork"]["votes"][1]);
    let parse = |raw: &[u8]| Validation::verify(raw).unwrap();
    let seq = parse(&a).sequence();
    c.receive_group(
        [&a, &a, &b]
            .into_iter()
            .map(|raw| (parse(raw), raw.as_slice())),
        1000,
    )
    .unwrap();
    assert_eq!(c.conflicts[&seq].len(), 1);
    assert_eq!(c.traffic.acquisition.vote_groups.load(Relaxed), 1);
    assert_eq!(c.traffic.acquisition.vote_writes.load(Relaxed), 2);
    drop(c.journal.take());
    let mut replay = make();
    journal::Journal::open(&p, |event| {
        assert_eq!(event[0], 2);
        replay.receive_vote(
            parse(&event[5..]),
            u32::from_be_bytes(event[1..5].try_into().unwrap()),
            &event[5..],
        )
    })
    .unwrap();
    assert_eq!(c.conflicts, replay.conflicts);
    assert_eq!(c.excluded, replay.excluded);
}
