//! One writer. Network and sleep never hold the store lock.
use crate::*;
use log::{
    Level::{Info, Warn},
    Log,
};
use peer::Role;
use secp256k1::SecretKey;
use std::sync::{
    Arc, Mutex, MutexGuard,
    atomic::{AtomicBool, Ordering},
};
use telemetry::acquisition::Work;

pub struct State {
    pub metrics: bool,
    pub optional_history: bool,
    pub accounts: Option<account::Shared>,
    pub native: Option<chain::Chain>,
    pub authority: Option<live::Shared>,
    pub network: u32,
    pub max_age: u32,
}
pub type Shared = Arc<Mutex<State>>;
pub fn lock(s: &Shared) -> Result<MutexGuard<'_, State>> {
    s.lock().map_err(|_| "store thread failed".into())
}
pub struct Routes {
    pub live: live::Shared,
    pub log: Log,
    pub network: u32,
    pub peers: Vec<SocketAddr>,
    pub fallback: Vec<String>,
    pub key: SecretKey,
    pub cursor: usize,
    pub session: Option<wire::Session>,
}
impl Routes {
    pub fn peer<T>(&mut self, op: impl FnOnce(&mut wire::Session) -> Result<T>) -> Result<T> {
        self.attempt(None, Role::Other, &mut None, |s, _| op(s))
    }
    fn peer_for<T>(
        &mut self,
        seq: Option<u32>,
        op: impl FnOnce(&mut wire::Session) -> Result<T>,
    ) -> Result<T> {
        self.attempt(seq, Role::Body, &mut None, |s, _| op(s))
    }
    fn reusable(&self, session: &wire::Session, seq: Option<u32>) -> Result<bool> {
        let Some(n) = seq else { return Ok(true) };
        let addr = session.stream.get_ref().0.peer_addr()?;
        let c = self.live.lock().map_err(|_| "collector")?;
        let at = Instant::now();
        let rank = c.peers.history_rank(&[addr], n, at);
        Ok(rank < 3 && rank == c.peers.history_rank(&self.peers, n, at))
    }
    fn attempt<T>(
        &mut self,
        seq: Option<u32>,
        role: Role,
        used: &mut Option<SocketAddr>,
        op: impl FnOnce(&mut wire::Session, bool) -> Result<T>,
    ) -> Result<T> {
        // On a prompt retry exclude the failed IP even if its cooldown has
        // elapsed while we were waiting for votes or for the scheduler.
        let excluded = used.take();
        let started = Instant::now();
        let outcome = |addr, error: Option<&(dyn std::error::Error + 'static)>, cost| {
            if let Ok(mut c) = self.live.lock() {
                c.peers.result(addr, role, error, started.elapsed());
                if role == Role::Live {
                    c.peers.live_sample(addr, cost);
                }
            }
        };
        let (preferred, spare) = if role == Role::Live {
            let warm = self
                .session
                .as_ref()
                .and_then(|s| s.stream.get_ref().0.peer_addr().ok());
            let mut c = self.live.lock().map_err(|_| "collector")?;
            let slot = c
                .peers
                .live_route(
                    &self.peers,
                    self.cursor,
                    seq.ok_or("no live target")?,
                    excluded,
                    warm,
                )
                .ok_or("peer cooldown")?;
            // This only sizes the initial silence budget. Check eligibility
            // again at failure and at the start of any sequential alternate.
            let spare = excluded.is_none()
                && c.peers
                    .select_except(
                        &self.peers,
                        self.cursor,
                        Instant::now(),
                        None,
                        Some(self.peers[slot]),
                    )
                    .is_some();
            (Some(slot), spare)
        } else {
            (None, false)
        };
        let mut session = match self.session.take() {
            Some(s)
                if excluded.is_none()
                    && match preferred {
                        Some(i) => s.stream.get_ref().0.peer_addr()? == self.peers[i],
                        None => {
                            s.deadline.saturating_duration_since(Instant::now())
                                > Duration::from_secs(10)
                                && self.reusable(&s, seq)?
                        }
                    } =>
            {
                s
            }
            _ => {
                let slot = if let Some(i) = preferred {
                    i
                } else {
                    self.live
                        .lock()
                        .map_err(|_| "collector")?
                        .peers
                        .select_except(&self.peers, self.cursor, Instant::now(), seq, excluded)
                        .ok_or("peer cooldown")?
                };
                let addr = *self.peers.get(slot).ok_or("missing peer")?;
                self.cursor = (slot + 1) % self.peers.len();
                *used = Some(addr);
                let stream = wire::transport(peer::connect(addr, self.network, &self.key))
                    .inspect_err(|e| {
                        outcome(addr, Some(e.as_ref()), None);
                    })?;
                let mut session = wire::Session::new(stream, 60);
                let session_slot = {
                    let mut c = self.live.lock().map_err(|_| "collector")?;
                    session.monitor(c.traffic.clone());
                    c.hints.new_slot()
                };
                session.stats.slot = session_slot;
                self.log.event(
                    Info,
                    "Overlay",
                    format_args!("Established signed peer session in slot {session_slot}"),
                );
                session
            }
        };
        session.stats.live = Some(self.live.clone());
        let addr = session.stream.get_ref().0.peer_addr()?;
        *used = Some(addr);
        let result = op(&mut session, spare);
        let cost = (role == Role::Live && result.is_ok())
            .then(|| session.live_cost_ms())
            .flatten();
        outcome(addr, result.as_ref().err().map(|e| e.as_ref() as _), cost);
        if result.is_ok() {
            self.session = Some(session);
        }
        result
    }
    fn body(
        &mut self,
        seq: u32,
        expected: xrplite::LedgerHash,
        work: Work,
    ) -> Result<acquire::Ledger> {
        let check = |l: acquire::Ledger| -> Result<_> {
            l.header.check_hash(expected)?;
            Ok(l)
        };
        match self.peer_for(Some(seq), |s| {
            s.work = Some(work);
            check(acquire::ledger(s, seq)?)
        }) {
            Ok(l) => return Ok(l),
            Err(e) if self.fallback.is_empty() => return Err(e),
            Err(e) => self.log.event(
                Warn,
                "InboundLedger",
                format_args!(
                    "Peer failed to supply body {seq} ({})",
                    log::reason(e.as_ref())
                ),
            ),
        }
        for (slot, url) in self.fallback.iter().enumerate() {
            match fallback::fetch(url, seq, Some(self.network)).and_then(check) {
                Ok(l) => {
                    self.log.event(
                        Info,
                        "InboundLedger",
                        format_args!("Matched body {seq} from fallback {slot}"),
                    );
                    return Ok(l);
                }
                Err(e) => self.log.event(
                    Warn,
                    "InboundLedger",
                    format_args!(
                        "Fallback {slot} failed for body {seq} ({})",
                        log::reason(e.as_ref())
                    ),
                ),
            }
        }
        Err("no matching complete body".into())
    }
}
fn diagnostic(
    s: &Shared,
    r: &mut Routes,
    stop: &AtomicBool,
    discovery: &history::Discovery,
) -> Result<()> {
    let live = r.live.clone();
    let log = r.log;
    let batches = live
        .lock()
        .map_err(|_| "collector")?
        .tuning
        .observer_batches;
    r.attempt(None, Role::Observer, &mut None, |session, _| {
        while !stop.load(Ordering::Relaxed)
            && session.deadline.saturating_duration_since(Instant::now()) > Duration::from_secs(3)
        {
            if batches {
                session.observe()?;
            } else {
                session.next()?;
            }
            discovery.serve(session, &live, s, stop)?;
        }
        log.event(Info, "Overlay", format_args!("{}", session.stats));
        session.renew();
        Ok(())
    })
}
fn backoff(n: u32) -> u64 {
    (1u64 << n.min(6)).min(60)
}
fn distribute(peers: &[SocketAddr], target: usize) -> Vec<Vec<SocketAddr>> {
    let mut seen = std::collections::BTreeSet::new();
    let mut slots = Vec::<Vec<SocketAddr>>::new();
    for &addr in peers {
        if !seen.insert(addr.ip()) {
            continue;
        }
        let slot = (seen.len() - 1) % target;
        if slot == slots.len() {
            slots.push(vec![]);
        }
        slots[slot].push(addr);
    }
    slots
}
#[test]
fn disjoint_routes() {
    let peers = ["1.1.1.1:1", "1.1.1.1:2", "2.2.2.2:1", "3.3.3.3:1"].map(|s| s.parse().unwrap());
    assert_eq!(
        distribute(&peers, 2),
        vec![vec![peers[0], peers[3]], vec![peers[2]]]
    );
    assert_eq!(distribute(&peers, 6).len(), 3);
}
impl State {
    pub fn chain(&mut self) -> Result<&mut chain::Chain> {
        self.native.as_mut().ok_or_else(|| "missing chain".into())
    }
}
fn width(slots: usize, successes: usize, start: u32, floor: u32) -> usize {
    slots
        .min(3)
        .min(1 + successes / 4)
        .min(start.saturating_sub(floor) as usize)
}
#[test]
fn bounded_history_window() {
    assert_eq!(width(3, 0, 50, 1), 1);
    assert_eq!(width(50, 16, 50, 1), 3);
    assert_eq!(width(3, 8, 50, 48), 2);
    assert_eq!(width(3, 8, 50, 49), 1);
    assert_eq!(width(1, 8, 50, 1), 1);
}

fn history_allowed(join: bool, waiting: usize, optional: bool) -> bool {
    join || (optional && waiting == 0)
}

// One prompt retry only for network timeouts. The failing endpoint already
// entered cooldown. Keep the normal backoff for a second failure.
fn retry_delay(failures: u32, timeout: bool, alternate: bool) -> Duration {
    if failures == 1 && timeout && alternate {
        Duration::from_millis(200)
    } else {
        Duration::from_secs(backoff(failures.min(4)))
    }
}
#[test]
fn live_priority_and_retry() {
    assert!(!history_allowed(false, 1, true));
    assert!(history_allowed(true, 3, false));
    assert!(history_allowed(false, 0, true));
    assert!(!history_allowed(false, 0, false));
    let timeout =
        wire::transport::<()>(Err(io::Error::from(io::ErrorKind::TimedOut).into())).unwrap_err();
    assert!(timeout.is::<wire::Timeout>());
    let storage: Box<dyn std::error::Error + Send + Sync> =
        io::Error::from(io::ErrorKind::TimedOut).into();
    assert!(!storage.is::<wire::Timeout>());
    let malformed = wire::transport::<()>(Err("invalid frame".into())).unwrap_err();
    assert!(!malformed.is::<wire::Timeout>());
    assert_eq!(retry_delay(1, true, true).as_millis(), 200);
    assert_eq!(retry_delay(2, true, true).as_secs(), 4);
    assert_eq!(retry_delay(1, false, true).as_secs(), 2);
    assert_eq!(retry_delay(1, true, false).as_secs(), 2);
    let mut peers = peer::Book::default();
    let seeds = [
        "1.1.1.1:51235".parse().unwrap(),
        "8.8.8.8:51235".parse().unwrap(),
        "9.9.9.9:51235".parse().unwrap(),
    ];
    for i in 0..2 {
        let used = peers.select(&seeds, 0, Instant::now(), None).unwrap();
        assert_eq!(used, i);
        peers.outcome(seeds[used], false, Duration::from_secs(5));
        assert_eq!(
            peers.select_except(&seeds, 0, Instant::now(), None, Some(seeds[i])),
            Some(i + 1)
        );
    }
    // After two failed attempts the writer waits the full four seconds.
    // The healthy route must win even if both cooldowns have expired.
    let resumed = Instant::now() + retry_delay(2, true, true);
    assert_eq!(peers.select(&seeds, 0, resumed, None), Some(2));
    peers.outcome(seeds[2], true, Duration::from_millis(250));
    assert_eq!(peers.select(&seeds, 0, resumed, None), Some(2));
    let later = Instant::now() + Duration::from_secs(3);
    let mut same_ip = seeds[0];
    same_ip.set_port(51236);
    assert_eq!(
        peers.select_except(&[same_ip], 0, later, None, Some(seeds[0])),
        None
    );
    assert_eq!(
        peers.select_except(&seeds[..1], 0, later, None, Some(seeds[0])),
        None
    );
    assert_eq!(
        peers.select_except(&seeds[..2], 0, later, None, Some(seeds[0])),
        Some(1)
    );
}

// Only a just-published direct parent can arm idle proof preparation.
// Do not carry an opportunity over a gap, suspension, or route failure.
struct IdleProof {
    parent: xrplite::RawLedgerHeader,
    released: Instant,
    rounds: u8,
}
impl IdleProof {
    fn active(&self, now: Instant) -> bool {
        self.rounds < acquire::IDLE_ROUNDS
            && now.saturating_duration_since(self.released) < Duration::from_millis(1500)
    }
}
#[test]
fn idle_proof_budget_expires() {
    let released = Instant::now();
    let mut job = IdleProof {
        parent: xrplite::RawLedgerHeader::try_from(
            &include_bytes!("../../../tests/fixtures/109037289.bin")[..],
        )
        .unwrap(),
        released,
        rounds: 0,
    };
    assert!(job.active(released));
    assert!(!job.active(released + Duration::from_millis(1500)));
    job.rounds = acquire::IDLE_ROUNDS;
    assert!(!job.active(released));
}

mod history;
use history::backfill;
#[derive(Default)]
struct DirectWait(Option<u32>);
impl DirectWait {
    fn start(&mut self, seq: u32, failures: u32, announced: bool) -> bool {
        if failures != 0 || announced || self.0 == Some(seq) {
            return false;
        }
        self.0 = Some(seq);
        true
    }
}
#[test]
fn direct_wait_never_repeats_or_delays_an_alternate() {
    let mut wait = DirectWait::default();
    assert!(!wait.start(42, 0, true));
    assert!(wait.start(43, 0, false));
    assert!(!wait.start(43, 0, false));
    assert!(!wait.start(44, 1, false));
    assert!(wait.start(45, 0, false));
}

// Wake only for an opportunity that was still paced at selection time.
// Once due, a rejected candidate must fall back to the normal idle wait.
#[derive(Default)]
struct PreparationWait(Option<Instant>);
impl PreparationWait {
    fn ready(&mut self, due: Instant, now: Instant) -> bool {
        self.0 = (due > now).then_some(due);
        self.0.is_none()
    }
    fn timeout(&self, now: Instant) -> Duration {
        let normal = Duration::from_millis(100);
        self.0
            .map_or(normal, |t| t.saturating_duration_since(now).min(normal))
    }
}
#[test]
fn paced_preparation_wakes_once_without_catch_up() {
    let at = Instant::now();
    let due = at + Duration::from_millis(125);
    let mut wait = PreparationWait::default();
    assert!(!wait.ready(due, at));
    assert_eq!(wait.timeout(at), Duration::from_millis(100));
    assert_eq!(
        wait.timeout(at + Duration::from_millis(90)),
        Duration::from_millis(35)
    );
    assert_eq!(
        wait.timeout(at + Duration::from_millis(130)),
        Duration::ZERO
    );
    assert!(wait.ready(due, due));
    assert_eq!(wait.timeout(due), Duration::from_millis(100));
}
fn track(s: &Shared, r: &mut Routes, stop: &AtomicBool, background: bool) -> Result<()> {
    let live = r.live.clone();
    let collect = || live.lock().map_err(|_| "collector");
    let traffic = collect()?.traffic.clone();
    let wake = collect()?.subscribe_writer();
    let tuning = collect()?.tuning;
    let mut direct_wait = tuning.direct_wait.then(DirectWait::default);
    let mut idle: Option<IdleProof> = None;
    let mut listened = None;
    let mut staging = acquire::Staging::default();
    let mut skip_peer = None;
    let mut parent_cache = None;
    let mut proofs = acquire::ProofCache::default();
    let mut last_history = Instant::now();
    let mut inline = history::Inline::default();
    let mut last_scrub = Instant::now();
    let mut failures = 0u32;
    while !stop.load(Ordering::Relaxed) {
        let mut early = None;
        let mut eligible = None;
        let mut paced = PreparationWait::default();
        let ready = inline.ready(Instant::now(), traffic.acquisition.get(Work::History));
        let (batch, history, repair, first, probe, parent, waiting, join, priority) = {
            let mut state = lock(s)?;
            let optional = state.optional_history;
            let st = state.chain()?;
            let mut c = collect()?;
            // Under this lock, any pending wake precedes the selection below.
            // Later arrivals stay queued even if the writer has yet to wait.
            let _ = wake.try_recv();
            let at = now()?;
            require(!c.blocked && !st.failed, "trust halted")?;
            if last_scrub.elapsed() >= Duration::from_secs(10) {
                st.check_disk(r.log)?;
                st.scrub()?;
                last_scrub = Instant::now();
            }
            if !c.tick(at)? || st.pressure == chain::Pressure::BodiesPaused {
                idle = None;
                staging.ready = None;
                proofs = acquire::ProofCache::default();
                parent_cache = None;
                let isolated = c.peers.diversity() < 2;
                drop(c);
                drop(state);
                if isolated && r.peer(|socket| socket.next().map(|_| ())).is_err() {
                    std::thread::sleep(Duration::from_secs(2));
                }
                std::thread::sleep(Duration::from_millis(200));
                continue;
            }
            let repair = st
                .repair
                .first()
                .map(|&n| st.header(n).map(|h| (n, h.hash())))
                .transpose()?;
            let mut batch = None;
            let mut probe = None;
            if repair.is_none() && st.pending.is_none() {
                if st.through > 0 {
                    let parent = st.header(st.through)?;
                    let empty = Default::default();
                    let known = parent_cache
                        .as_ref()
                        .filter(|(h, _)| *h == parent.hash())
                        .map(|(_, d)| d);
                    batch = c.successor(st.through, at, Some(known.unwrap_or(&empty)));
                    if known.is_none_or(|set| set.is_empty())
                        && at.abs_diff(parent.close_time()) <= 10
                    {
                        eligible = c.early_target(st.through, at);
                        if let Some((n, hash)) = eligible
                            && batch.is_none()
                            && failures == 0
                            && skip_peer.is_none()
                            && let Some(session) =
                                r.session.as_ref().filter(|s| s.work == Some(Work::Live))
                            && let Ok(addr) = session.stream.get_ref().0.peer_addr()
                            && c.peers.early_route(addr, n)
                        {
                            let body = staging.attempted == Some(n);
                            let ready = !tuning.idle_proofs
                                || listened != Some(n)
                                || session.stats.announced(n, hash.as_bytes());
                            if ((!body && ready)
                                || (body
                                    && tuning.early_body
                                    && staging.can_prepare(Instant::now())))
                                && paced.ready(session.request_due(), Instant::now())
                            {
                                early = Some((n, hash, addr, parent.hash(), body));
                            }
                        }
                    }
                    if batch.is_none()
                        && known.is_none()
                        && c.successor(st.through, at, None).is_some()
                    {
                        probe = Some(xrplite::RawLedgerHeader::try_from(
                            parent.wire_bytes().as_slice(),
                        )?);
                    }
                }
                if batch.is_none() {
                    batch = c.select(st.through, st.policy.rounds, at);
                }
            }
            let first = st.through == 0 || batch.as_ref().is_some_and(|v| v.len() > 1);
            let parent = if !first && batch.is_some() {
                Some(*st.header(st.through)?.wire_bytes())
            } else {
                None
            };
            if idle.as_ref().is_some_and(|job| {
                !job.active(Instant::now())
                    || job.parent.sequence() != st.through
                    || !st
                        .header(st.through)
                        .is_ok_and(|h| h.hash() == job.parent.hash())
                    || at.abs_diff(job.parent.close_time()) > 10
            }) {
                idle = None;
            }
            let waiting = if batch.is_some() || probe.is_some() || !background || idle.is_some() {
                c.waiting(st.through, at)
            } else {
                0
            };
            let history = if !background
                && (st.pending.is_some() || ready)
                && repair.is_none()
                && batch.is_none()
                && probe.is_none()
                && history_allowed(st.pending.is_some(), waiting, optional)
                && last_history.elapsed() >= Duration::from_secs(1)
                && st.can_fill()
            {
                st.target()
            } else {
                None
            };
            let join = st.pending.is_some();
            let priority = !background
                && optional
                && ready
                && repair.is_none()
                && !join
                && (waiting > 0 || batch.is_some() || probe.is_some())
                && st.can_fill()
                && st.target().is_some();
            (
                batch, history, repair, first, probe, parent, waiting, join, priority,
            )
        };
        if batch.is_some()
            || probe.is_some()
            || first
            || repair.is_some()
            || join
            || history.is_some()
            || waiting > 0
            || failures != 0
            || skip_peer.is_some()
            || eligible.is_some()
        {
            idle = None;
        }
        if let Some(job) = &mut idle
            && let Some(session) = r.session.as_mut()
            && session.work == Some(Work::Live)
            && paced.ready(session.request_due(), Instant::now())
        {
            let addr = session.stream.get_ref().0.peer_addr()?;
            let start = Instant::now();
            job.rounds += 1;
            let metrics = &traffic.acquisition;
            metrics.idle_proof_rounds.fetch_add(1, Ordering::Relaxed);
            session.begin_early();
            match proofs.prepare_round(session, &job.parent) {
                Ok(()) => {
                    session.begin_live();
                    if let Ok(registry) = proofs.cached_registry(&job.parent) {
                        parent_cache = Some((job.parent.hash(), registry));
                        metrics.idle_proof_ready.fetch_add(1, Ordering::Relaxed);
                        idle = None;
                    }
                }
                Err(e) => {
                    metrics.idle_proof_failures.fetch_add(1, Ordering::Relaxed);
                    idle = None;
                    r.session = None;
                    collect()?
                        .peers
                        .idle_proof_failed(addr, e.as_ref(), start.elapsed());
                    r.log.event(log::Level::Debug, "Acquisition", format_args!(
                        "Idle proof failed ({}). Pausing idle proofs on this route for 30 seconds",
                        log::reason(e.as_ref())
                    ));
                }
            }
            continue;
        }
        staging.retain(eligible, Instant::now());
        // A peer can still be closing the ledger after local quorum. Give
        // the warm route one bounded read, then reselect even on silence.
        if !first
            && !join
            && repair.is_none()
            && staging.ready.is_none()
            && let Some(wait) = &mut direct_wait
            && let Some(&[(n, hash)]) = batch.as_deref()
            && let Some(session) = r.session.as_mut().filter(|s| s.work == Some(Work::Live))
            && wait.start(n, failures, session.stats.announced(n, hash.as_bytes()))
        {
            let addr = session.stream.get_ref().0.peer_addr()?;
            let start = Instant::now();
            let metrics = &traffic.acquisition;
            metrics.direct_waits.fetch_add(1, Ordering::Relaxed);
            if let Err(e) = session.await_announcement(n, hash.as_bytes(), true) {
                r.session = None;
                collect()?
                    .peers
                    .result(addr, Role::Idle, Some(e.as_ref()), start.elapsed());
            } else if session.stats.announced(n, hash.as_bytes()) {
                metrics.direct_announcements.fetch_add(1, Ordering::Relaxed);
            }
            continue;
        }
        // At most one base request per successor, only on the already warm
        // writer. Never reconnect, retry or start an alternate for speculation.
        if batch.is_none()
            && !first
            && repair.is_none()
            && !join
            && let Some((n, hash, addr, parent, body)) = early
            // Preparation can precede the probe only while a normal
            // acquisition is not ready. Reselect after each single request.
            && let Some(session) = r.session.as_mut()
        {
            let start = Instant::now();
            if body {
                // Selection just rechecked signed support, route coverage and
                // absence of higher priority work. Discard mismatched slots.
                if let Some((_, b)) = &mut staging.ready
                    && b.header.parent_hash() == parent
                {
                    staging.body_after = Some(start + Duration::from_secs(30));
                    traffic.early_body_attempts.fetch_add(1, Ordering::Relaxed);
                    session.begin_early();
                    if let Err(e) = b.prepare(session) {
                        staging.body_after = Some(start + Duration::from_secs(60));
                        r.session = None;
                        collect()?.peers.result(
                            addr,
                            Role::Early,
                            Some(e.as_ref()),
                            start.elapsed(),
                        );
                    } else {
                        session.begin_live();
                    }
                } else {
                    staging.ready = None;
                }
                continue;
            }
            if tuning.idle_proofs && !session.stats.announced(n, hash.as_bytes()) {
                listened = Some(n);
                traffic
                    .acquisition
                    .announcement_waits
                    .fetch_add(1, Ordering::Relaxed);
                if let Err(e) = session.await_announcement(n, hash.as_bytes(), false) {
                    r.session = None;
                    collect()?
                        .peers
                        .result(addr, Role::Idle, Some(e.as_ref()), start.elapsed());
                }
                // Incoming votes or conflicts may have changed the decision.
                continue;
            }
            staging.attempted = Some(n);
            traffic.early_attempts.fetch_add(1, Ordering::Relaxed);
            session.begin_early();
            let expected = direct_wait.as_ref().map(|_| hash);
            match acquire::candidate_base(session, n, expected).and_then(|b| {
                require(
                    b.header.hash() == hash && b.header.parent_hash() == parent,
                    "unexpected ledger reply",
                )?;
                Ok(b)
            }) {
                Ok(b) => {
                    session.begin_live();
                    staging.ready = Some((start, b));
                }
                Err(e) => {
                    r.session = None;
                    collect()?
                        .peers
                        .result(addr, Role::Early, Some(e.as_ref()), start.elapsed());
                }
            }
            continue;
        }
        if join || repair.is_some() || first {
            staging.ready = None;
            proofs = acquire::ProofCache::default();
            parent_cache = None;
        }
        let mut used = skip_peer;
        let mut timing = anchor::Attempt::new(
            batch
                .as_ref()
                .map_or_else(|| probe.as_ref().map_or(0, |h| h.sequence()), |b| b[0].0),
        );
        let parent_probe = batch.is_none() && probe.is_some();
        let live_request = batch.is_some() || parent_probe;
        let kind = if live_request {
            Work::Live
        } else if repair.is_some() {
            Work::Repair
        } else if join {
            Work::Join
        } else {
            Work::History
        };
        let counts = traffic.acquisition.get(kind);
        let started = Instant::now();
        let busy = live_request || repair.is_some() || history.is_some();
        let run = || -> Result<bool> {
            if let Some(batch) = batch {
                let bodies =
                    r.attempt(Some(timing.seq), Role::Live, &mut used, |session, spare| {
                        session.begin_live();
                        session.deep_live = tuning.deep_live && !first;
                        session.limit_silence =
                            tuning == live::Tuning::LOW_LATENCY && !first && failures == 0 && spare;
                        batch
                            .into_iter()
                            .enumerate()
                            .map(|(i, (n, h))| {
                                let prepared = staging.take((n, h));
                                if prepared.as_ref().is_some_and(acquire::Base::prepared) {
                                    traffic.early_body_reused.fetch_add(1, Ordering::Relaxed);
                                }
                                if prepared.is_some() {
                                    traffic.early_reused.fetch_add(1, Ordering::Relaxed);
                                }
                                let expected = (!first && direct_wait.is_some()).then_some(h);
                                anchor::fetch(
                                    session,
                                    (n, h),
                                    |s| match prepared {
                                        Some(data) => Ok(data),
                                        None => acquire::candidate_base(s, n, expected),
                                    },
                                    first && i == 0,
                                    parent.as_ref(),
                                    &mut timing,
                                    &mut proofs,
                                )
                            })
                            .collect::<Result<Vec<_>>>()
                    })?;
                timing.enter(anchor::Phase::Commit);
                let locking = Instant::now();
                let mut state = lock(s)?;
                let st = state.chain()?;
                let mut c = collect()?;
                let locked = Instant::now();
                let support = bodies
                    .first()
                    .and_then(|a| c.announced(timing.seq, a.body.header.hash()));
                st.commit(&mut c, &bodies)?;
                let committed = Instant::now();
                counts
                    .committed
                    .fetch_add(bodies.len() as u64, Ordering::Relaxed);
                st.prune(&mut c)?;
                let (through, pending) = (st.through, st.pending.is_some());
                let peak = r.session.as_mut().and_then(wire::Session::take_peak_reply);
                let direct = !first && !pending && timing.seq == through;
                if tuning == live::Tuning::LOW_LATENCY
                    && direct
                    && let (Some(addr), Some(elapsed)) = (used, peak)
                {
                    c.peers.direct_reply(addr, elapsed, committed);
                }
                let prepare_idle = tuning.idle_proofs
                    && used.is_some_and(|addr| c.peers.idle_proof_ready(addr, committed));
                drop(c);
                drop(state);
                let released = Instant::now();
                if !pending {
                    traffic.notifications.publish();
                }
                if direct {
                    parent_cache = bodies.last().and_then(|a| {
                        let h = &a.body.header;
                        proofs
                            .cached_registry(h)
                            .ok()
                            .map(|registry| (h.hash(), registry))
                    });
                    if prepare_idle
                        && parent_cache.is_none()
                        && let Some(last) = bodies.last()
                    {
                        idle = Some(IdleProof {
                            parent: xrplite::RawLedgerHeader::try_from(
                                last.body.header.wire_bytes().as_slice(),
                            )?,
                            released,
                            rounds: 0,
                        });
                    }
                    r.log.event(log::Level::Debug, "Acquisition", format_args!("Published ledger {through}, support to unlock {:?}, before attempt {:?}, network {:?}, locks {:?}, commit {:?}, prune {:?}", support.and_then(|t| released.checked_duration_since(t)), support.and_then(|t| started.checked_duration_since(t)),timing.network(),locked-locking,committed-locked,released-committed));
                    traffic.latency.record(telemetry::latency::Publication {
                        seq: through,
                        support: support.filter(|t| *t <= started),
                        selection: started,
                        network: timing.network(),
                        locks: locked - locking,
                        commit: committed - locked,
                        prune: released - committed,
                        released,
                    });
                }
                r.log.event(
                    log::Level::Debug,
                    "InboundLedger",
                    format_args!(
                        "{timing}. {waiting} supported round{} at start",
                        if waiting == 1 { "" } else { "s" }
                    ),
                );
                r.log.event(
                    log::Level::Debug,
                    "LedgerMaster",
                    format_args!(
                        "Verified through ledger {}{}",
                        through,
                        if pending {
                            ". Filling a gap before advancing"
                        } else {
                            ""
                        }
                    ),
                );
            } else if let Some(parent) = probe {
                let disabled = r.attempt(
                    Some(parent.sequence()),
                    Role::Live,
                    &mut used,
                    |session, _| {
                        session.begin_live();
                        timing.enter(anchor::Phase::Proofs);
                        let paths = proofs.paths(session, &parent)?;
                        Ok(xrplite::quorum::ParentProofs {
                            negative_unl: &acquire::refs(&paths.0),
                            amendments: &acquire::refs(&paths.1),
                        }
                        .registry(&parent)?)
                    },
                )?;
                parent_cache = Some((parent.hash(), disabled));
            } else if let Some((n, h)) = repair.or(history) {
                last_history = Instant::now();
                let body = r.body(n, h, kind)?;
                if repair.is_some() {
                    lock(s)?.chain()?.restore(&body)?;
                    counts.committed.fetch_add(1, Ordering::Relaxed);
                } else if history::commit(s, &live, stop, &body, kind)? && kind == Work::History {
                    inline.committed();
                }
            } else {
                return Ok(false);
            }
            Ok(true)
        };
        let work = if busy {
            let result = counts.attempt(run);
            let elapsed = started.elapsed();
            counts.finish(elapsed, result.is_err());
            if live_request && (parent_probe || result.is_err()) {
                r.log.event(
                    log::Level::Debug,
                    "Acquisition",
                    format_args!(
                        "{} {}. {timing}",
                        if parent_probe {
                            "Parent probe"
                        } else {
                            "Live attempt"
                        },
                        if result.is_err() {
                            "failed"
                        } else {
                            "completed"
                        }
                    ),
                );
            }
            if parent_probe {
                traffic.acquisition.probes.fetch_add(1, Ordering::Relaxed);
                traffic
                    .acquisition
                    .probe_ms
                    .fetch_add(elapsed.as_millis() as u64, Ordering::Relaxed);
            }
            result
        } else {
            Ok(false)
        };
        if priority {
            traffic
                .acquisition
                .get(Work::History)
                .priority_ms
                .fetch_add(started.elapsed().as_millis() as u64, Ordering::Relaxed);
        }
        let wait = match work {
            Ok(true) => {
                failures = 0;
                skip_peer = None;
                continue;
            }
            Ok(false) => 1,
            Err(e) if kind == Work::History => {
                r.session = None;
                traffic.acquisition.history_progress(false, Instant::now());
                let delay = inline.failed(Instant::now(), counts);
                r.log.event(
                    Info,
                    "InboundLedger",
                    format_args!(
                        "History fetch incomplete ({}), retry in {delay} ms",
                        log::reason(e.as_ref())
                    ),
                );
                continue;
            }
            Err(e) => {
                failures = failures.saturating_add(1);
                r.session = None;
                skip_peer = None;
                let timeout = live_request && e.is::<wire::Timeout>();
                let alternate = if timeout && failures == 1 && used.is_some() {
                    let c = collect()?;
                    c.healthy(now()?)
                        && c.peers.diversity() >= 2
                        && c.peers
                            .select_except(&r.peers, r.cursor, Instant::now(), None, used)
                            .is_some()
                } else {
                    false
                };
                let delay = retry_delay(failures, timeout, alternate);
                if live_request {
                    let newer = collect()?.waiting(timing.seq, now()?);
                    let next = if alternate {
                        skip_peer = used;
                        "Trying another peer"
                    } else {
                        "Retrying"
                    };
                    r.log.event(
                        Warn,
                        "InboundLedger",
                        format_args!(
                            "Acquisition delayed while {} ({}). {timing}. {newer} newer supported round{}. {next} in {} ms",
                            timing.phase.label(),
                            log::reason(e.as_ref()),
                            if newer == 1 { "" } else { "s" },
                            delay.as_millis()
                        ),
                    );
                } else {
                    r.log.event(
                        Warn,
                        "InboundLedger",
                        format_args!(
                            "Body acquisition delayed ({}). Retrying in {} seconds",
                            log::reason(e.as_ref()),
                            delay.as_secs()
                        ),
                    );
                }
                (delay.as_millis() / 100) as u64
            }
        };
        if busy {
            history::wait(counts, wait * 100, true, stop, || false);
        } else {
            let start = Instant::now();
            if let Some(session) = r.session.as_mut()
                && let Err(e) = session.idle(tuning.preclose_cache)
            {
                if let Ok(addr) = session.stream.get_ref().0.peer_addr() {
                    collect()?
                        .peers
                        .result(addr, Role::Idle, Some(e.as_ref()), start.elapsed());
                }
                r.session = None;
            }
            // Only shorten idle waits. Never bypass cooldown or retry timers.
            let _ = wake.recv_timeout(paced.timeout(Instant::now()));
            if priority {
                counts
                    .priority_ms
                    .fetch_add(start.elapsed().as_millis() as u64, Ordering::Relaxed);
            }
        }
    }
    Ok(())
}
pub fn autonomous(
    s: Shared,
    mut r: Routes,
    stop: Arc<AtomicBool>,
    limit: usize,
    packs: bool,
    source: Option<(network::xrpla::Config, std::path::PathBuf)>,
) -> Result<()> {
    // With enough seeds keep a spare address in each acquisition route.
    // Peer advertisements can fill remaining observation slots.
    let target = if r.peers.len() >= 6 {
        limit.min(r.peers.len() - 2)
    } else {
        limit
    };
    let mut slots = distribute(&r.peers, target).into_iter();
    r.peers = slots.next().ok_or("missing candidates")?;
    // Reserve a route for fetches. Observation continues while disk or network is slow.
    let mut workers: Vec<_> = slots.collect();
    let live = r.live.clone();
    {
        let mut c = live.lock().map_err(|_| "collector")?;
        for &a in r.peers.iter().chain(workers.iter().flatten()) {
            c.peers.reserve(a);
        }
    }
    let discovery = history::Discovery::default();
    let discovery = &discovery;
    std::thread::scope(|scope| {
        let mut handles = Vec::new();
        let write_stop = stop.clone();
        let state = s.clone();
        let mut writer = Routes {
            key: r.key,
            peers: r.peers.clone(),
            cursor: 0,
            network: r.network,
            log: r.log,
            live: r.live.clone(),
            fallback: r.fallback.clone(),
            session: None,
        };
        let lanes = workers.len().saturating_sub(2).min(3);
        if lanes == 0 && (packs || source.is_some()) {
            r.log.event(
                Warn,
                "Backfill",
                format_args!("Acceleration inactive without a dedicated history lane"),
            );
        }
        let history = if lanes > 0 {
            let mut routes = (0..lanes)
                .map(|i| Routes {
                    key: r.key,
                    peers: workers.remove(0),
                    cursor: 0,
                    network: r.network,
                    log: r.log,
                    live: r.live.clone(),
                    fallback: if i == 0 { r.fallback.clone() } else { vec![] },
                    session: None,
                })
                .collect::<Vec<_>>();
            let state = s.clone();
            let flag = stop.clone();
            Some(scope.spawn(move || {
                let result = backfill(&state, &mut routes, &flag, discovery, packs, source);
                flag.store(true, Ordering::Release);
                result
            }))
        } else {
            None
        };
        let background = history.is_some();
        let primary = scope.spawn(move || {
            let result = track(&state, &mut writer, &write_stop, background);
            write_stop.store(true, Ordering::Release);
            result
        });
        // The writer can be inside a peer call or backoff for multiple
        // clock intervals. This coordinator does neither network nor store I/O
        // on a normal sample. Keep the same clock checks at every admission.
        let mut next_clock = Instant::now();
        let mut clock_result = Ok(());
        while !stop.load(Ordering::Acquire) {
            if Instant::now() >= next_clock {
                clock_result = (|| -> Result<()> {
                    let mut c = live.lock().map_err(|_| "collector")?;
                    c.observe_clock(now()?, Instant::now())
                })();
                if clock_result.is_err() {
                    stop.store(true, Ordering::Release);
                    break;
                }
                next_clock = Instant::now() + Duration::from_secs(5);
            }
            if workers.is_empty()
                && handles.len() + 1 + lanes < limit
                && let Ok(mut c) = live.lock()
                && let Some(a) = c.peers.claim(None)
            {
                workers.push(vec![a]);
            }
            if let Some(peers) = workers.pop() {
                let mut route = Routes {
                    key: r.key,
                    peers,
                    cursor: 0,
                    network: r.network,
                    log: r.log,
                    live: r.live.clone(),
                    fallback: vec![],
                    session: None,
                };
                let state = s.clone();
                let flag = stop.clone();
                handles.push(scope.spawn(move || {
                    let mut failures = 0u32;
                    while !flag.load(Ordering::Acquire) {
                        // Healthy observation windows renew on their existing socket.
                        // A deferred dial is not a failure or a failed handshake.
                        if route.session.is_none() {
                            let permitted = match route.live.lock() {
                                Ok(mut c) => c.peers.reserve_observer(&route.peers, Instant::now()),
                                Err(_) => return,
                            };
                            if !permitted {
                                std::thread::sleep(Duration::from_millis(500));
                                continue;
                            }
                        }
                        if diagnostic(&state, &mut route, &flag, discovery).is_err() {
                            failures = failures.saturating_add(1);
                            for _ in 0..backoff(failures).max(5) * 10 {
                                if flag.load(Ordering::Relaxed) {
                                    return;
                                }
                                std::thread::sleep(Duration::from_millis(100));
                            }
                        } else {
                            failures = 0;
                        }
                    }
                }));
            }
            std::thread::sleep(Duration::from_millis(500));
        }
        for h in handles {
            h.join().map_err(|_| "peer thread")?;
        }
        if let Some(h) = history {
            h.join().map_err(|_| "backfill thread")??;
        }
        primary.join().map_err(|_| "writer thread")??;
        clock_result
    })
}
