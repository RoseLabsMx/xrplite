//! At most three bodies, including any retained speculative suffix.
//! Joining handles in sequence lets the exact parent commit before slow siblings.
use super::*;
use std::{
    hash::{BuildHasher, RandomState},
    sync::atomic::Ordering::Relaxed,
};
use telemetry::acquisition::{Counts, Failure, Work};
use xrplite::LedgerHash;

#[derive(Default)]
struct Pace {
    failures: u32,
    wins: usize,
}
impl Pace {
    fn retry(&mut self, committed: usize, failed: bool, jitter: u64) -> u64 {
        if committed > 0 {
            self.failures = 0;
            self.wins = (self.wins + committed).min(8);
            if failed {
                self.wins = self.wins.saturating_sub(4);
            }
        } else if failed {
            self.wins = 0;
            self.failures = (self.failures + 1).min(6);
        }
        if self.failures == 0 {
            return 750;
        }
        let base = (750u64 << self.failures).min(25000);
        base + jitter % (base / 5 + 1)
    }
}

// When a small peer set shares the writer route, delay only optional work.
// The writer continues its normal live, repair and join checks.
#[derive(Default)]
pub(super) struct Inline {
    pace: Pace,
    random: RandomState,
    until: Option<(Instant, Duration)>,
}
impl Inline {
    pub(super) fn ready(&mut self, at: Instant, counts: &Counts) -> bool {
        if let Some((start, delay)) = self.until {
            if at.saturating_duration_since(start) < delay {
                return false;
            }
            counts
                .backoff_ms
                .fetch_add(delay.as_millis() as u64, Relaxed);
            counts.delay_ms.store(0, Relaxed);
            self.until = None;
        }
        true
    }
    pub(super) fn failed(&mut self, at: Instant, counts: &Counts) -> u64 {
        let jitter = self.random.hash_one(at);
        let delay = self.pace.retry(0, true, jitter).max(2000 + jitter % 401);
        self.until = Some((at, Duration::from_millis(delay)));
        counts.delay_ms.store(delay, Relaxed);
        delay
    }
    pub(super) fn committed(&mut self) {
        self.pace.retry(1, false, 0);
    }
}

fn pause(ms: u64, stop: &AtomicBool, interrupt: impl FnMut() -> bool) {
    sleep_until(ms, stop, interrupt, std::thread::sleep);
}
fn sleep_until(
    ms: u64,
    stop: &AtomicBool,
    mut interrupt: impl FnMut() -> bool,
    mut sleep: impl FnMut(Duration),
) {
    let mut left = ms;
    while left > 0 && !stop.load(Ordering::Acquire) {
        let step = left.min(50);
        sleep(Duration::from_millis(step));
        left -= step;
        if left > 0 && (ms - left).is_multiple_of(1000) && interrupt() {
            break;
        }
    }
}

fn allowed(join: bool, waiting: usize, repairing: bool, optional: bool) -> bool {
    !repairing && history_allowed(join, waiting, optional)
}

#[derive(Clone, Copy)]
struct Plan {
    child: LedgerHash,
    n: u32,
    hash: LedgerHash,
    floor: u32,
    prefetch_floor: u32,
    work: Work,
}

fn plan(s: &Shared, live: &live::Shared, priority: &mut bool) -> Result<Option<Plan>> {
    let mut state = lock(s)?;
    let optional = state.optional_history;
    let st = state.chain()?;
    let c = live.lock().map_err(|_| "collector")?;
    let at = now()?;
    if st.failed
        || !st.repair.is_empty()
        || !c.healthy(at)
        || c.peers.diversity() < 2
        || !st.can_fill()
    {
        return Ok(None);
    }
    let Some((n, hash)) = st.target() else {
        return Ok(None);
    };
    let join = st.pending.is_some();
    if !join && c.traffic.acquisition.paused().is_some() {
        return Ok(None);
    }
    if !history_allowed(join, c.waiting(st.through, at), optional) {
        *priority = optional;
        return Ok(None);
    }
    Ok(Some(Plan {
        child: st.header(n.checked_add(1).ok_or("child overflow")?)?.hash(),
        n,
        hash,
        floor: if join { st.through } else { 0 },
        prefetch_floor: st.through.saturating_sub(2).saturating_sub(st.policy.count),
        work: if join { Work::Join } else { Work::History },
    }))
}

// Single owner. A later body is usable only after its exact child has
// become the current guarded boundary. Never feed staged data to joins.
type Counter = std::sync::atomic::AtomicU64;
#[derive(Default)]
struct Window<'a>(std::collections::VecDeque<(LedgerHash, acquire::Ledger, &'a Counter, Instant)>);
impl<'a> Window<'a> {
    fn size(l: &acquire::Ledger) -> usize {
        std::mem::size_of::<acquire::Ledger>()
            + l.rows.capacity() * std::mem::size_of::<(Vec<u8>, Vec<u8>)>()
            + l.rows
                .iter()
                .map(|(a, b)| a.capacity() + b.capacity())
                .sum::<usize>()
    }
    fn push(
        &mut self,
        child: LedgerHash,
        l: acquire::Ledger,
        source: &'a Counter,
        at: Instant,
        peak: &Counter,
    ) -> Result<()> {
        let size = Self::size(&l)
            + self
                .0
                .iter()
                .map(|(_, b, _, _)| Self::size(b))
                .sum::<usize>();
        require(
            self.0.len() < 3 && size <= 32 * 1024 * 1024,
            "history staging limit",
        )?;
        if let Some((_, last, _, _)) = self.0.back() {
            require(
                last.header.hash() == child
                    && last.header.parent_hash() == l.header.hash()
                    && last.header.sequence().checked_sub(1) == Some(l.header.sequence()),
                "unlinked staging",
            )?;
        }
        self.0
            .push_back((child, l, source, at + Duration::from_secs(10)));
        peak.fetch_max(size as u64, Relaxed);
        Ok(())
    }
    fn take(&mut self, p: Plan, at: Instant) -> Option<(acquire::Ledger, &'a Counter, Instant)> {
        let (child, l, source, expiry) = self.0.pop_front()?;
        if at >= expiry
            || p.work != Work::History
            || child != p.child
            || l.header.sequence() != p.n
            || l.header.hash() != p.hash
        {
            self.0.clear();
            return None;
        }
        Some((l, source, expiry))
    }
    fn admit(
        &mut self,
        p: Plan,
        now: Instant,
        commit: impl FnOnce(&acquire::Ledger) -> Result<bool>,
    ) -> Result<Option<bool>> {
        let Some((body, source, expiry)) = self.take(p, now) else {
            return Ok(None);
        };
        let ok = commit(&body)?;
        if ok {
            source.fetch_add(1, Relaxed);
        } else {
            self.0.push_front((p.child, body, source, expiry));
        }
        Ok(Some(ok))
    }
}

struct Request {
    n: u32,
    hash: LedgerHash,
    reply: std::sync::mpsc::SyncSender<Result<acquire::Ledger>>,
}

// One scheduled primary request can be claimed by an observer. The worker
// remains the sole owner of the target, verification and ordered commit.
#[derive(Default)]
pub(super) struct Discovery {
    wanted: std::sync::atomic::AtomicU32,
    slot: Mutex<Option<Request>>,
}
impl Discovery {
    fn offer(&self, n: u32, hash: LedgerHash, wait: Duration) -> Option<Result<acquire::Ledger>> {
        let (reply, rx) = std::sync::mpsc::sync_channel(1);
        *self.slot.lock().ok()? = Some(Request { n, hash, reply });
        self.wanted.store(n, Ordering::Release);
        let result = rx.recv_timeout(wait);
        self.wanted.store(0, Ordering::Release);
        if let Ok(body) = result {
            return Some(body);
        }
        // Cancel only an unclaimed job. A claim transfers exclusive ownership
        // until completion (bounded by the existing socket deadline).
        if self.slot.lock().ok()?.take().is_some() {
            return None;
        }
        Some(rx.recv().unwrap_or_else(|_| Err("observer stopped".into())))
    }

    fn claim(&self, n: u32) -> Option<Request> {
        let mut slot = self.slot.lock().ok()?;
        if slot.as_ref()?.n != n {
            return None;
        }
        let job = slot.take();
        self.wanted.store(0, Ordering::Release);
        job
    }

    pub(super) fn serve(
        &self,
        session: &mut wire::Session,
        live: &live::Shared,
        state: &Shared,
        stop: &AtomicBool,
    ) -> Result<()> {
        let n = self.wanted.load(Ordering::Acquire);
        let at = Instant::now();
        if n == 0
            || stop.load(Ordering::Relaxed)
            || session.deadline.saturating_duration_since(at) <= Duration::from_secs(10)
        {
            return Ok(());
        }
        let addr = session.stream.get_ref().0.peer_addr()?;
        if !matches!(plan(state,live,&mut false)?,Some(plan) if plan.n==n && plan.work==Work::History)
        {
            return Ok(());
        }
        let job = {
            let c = live.lock().map_err(|_| "collector")?;
            if c.peers.history_rank(&[addr], n, at) != 0 {
                return Ok(());
            }
            let Some(job) = self.claim(n) else {
                return Ok(());
            };
            c.traffic.acquisition.delegated.fetch_add(1, Relaxed);
            job
        };
        let result = fetch_on(session, n, Some(job.hash), Work::History);
        session.work = None;
        let ok = result.is_ok();
        let _ = job.reply.send(result);
        require(ok, "history observer failed")
    }
}

fn fetch_on(
    session: &mut wire::Session,
    seq: u32,
    expected: Option<LedgerHash>,
    work: Work,
) -> Result<acquire::Ledger> {
    session.work = Some(work);
    let base = acquire::base(session, seq)?;
    if let Some(hash) = expected {
        base.header.check_hash(hash)?;
    }
    acquire::body(session, base)
}

fn fetch(
    r: &mut Routes,
    seq: u32,
    expected: Option<LedgerHash>,
    work: Work,
) -> Result<acquire::Ledger> {
    let result = r.peer_for(Some(seq), |session| fetch_on(session, seq, expected, work));
    if result.is_err()
        && let Some(hash) = expected
    {
        for url in &r.fallback {
            if let Ok(l) = fallback::fetch(url, seq, Some(r.network))
                && l.header.hash() == hash
            {
                return Ok(l);
            }
        }
    }
    result
}

struct Batch {
    expected: LedgerHash,
    committed: usize,
    failed: Option<(usize, Failure)>,
    deferred: bool,
}
impl Batch {
    fn new(expected: LedgerHash) -> Self {
        Self {
            expected,
            committed: 0,
            failed: None,
            deferred: false,
        }
    }
    fn accept(
        &mut self,
        i: usize,
        result: Result<acquire::Ledger>,
        counts: &Counts,
        cache: &mut Vec<acquire::Ledger>,
        commit: impl FnOnce(&acquire::Ledger) -> Result<bool>,
    ) -> Result<()> {
        match result {
            Ok(l) if self.blocked() => cache.push(l),
            Ok(l) if l.header.hash() != self.expected => {
                counts.failure(Failure::Hash);
                self.failed = Some((i, Failure::Hash));
            }
            Ok(l) if commit(&l)? => {
                self.expected = l.header.parent_hash();
                self.committed += 1;
            }
            Ok(l) => {
                self.deferred = true;
                cache.push(l);
            }
            Err(e) if !self.blocked() => self.failed = Some((i, Failure::classify(e.as_ref()))),
            Err(_) => {}
        }
        Ok(())
    }

    fn blocked(&self) -> bool {
        self.failed.is_some() || self.deferred
    }
}

fn ordered<T: Send, R: Send>(
    routes: &mut [R],
    fetch: impl Fn(usize, &mut R) -> T + Sync,
    mut accept: impl FnMut(usize, T) -> Result<()>,
) -> Result<()> {
    std::thread::scope(|scope| {
        let fetch = &fetch;
        let jobs = routes
            .iter_mut()
            .enumerate()
            .map(|(i, r)| scope.spawn(move || fetch(i, r)))
            .collect::<Vec<_>>();
        for (i, job) in jobs.into_iter().enumerate() {
            accept(i, job.join().map_err(|_| "history thread")?)?;
        }
        Ok(())
    })
}

pub(super) fn commit(
    s: &Shared,
    live: &live::Shared,
    stop: &AtomicBool,
    body: &acquire::Ledger,
    work: Work,
) -> Result<bool> {
    admit(s, live, stop, body, work, None)
}
fn admit(
    s: &Shared,
    live: &live::Shared,
    stop: &AtomicBool,
    body: &acquire::Ledger,
    work: Work,
    child: Option<LedgerHash>,
) -> Result<bool> {
    let mut state = lock(s)?;
    let optional = state.optional_history;
    let st = state.chain()?;
    let mut c = live.lock().map_err(|_| "collector")?;
    let at = now()?;
    let join = st.pending.is_some();
    if st.failed
        || (!join && c.traffic.acquisition.paused().is_some())
        || !c.tick(at)?
        || !st.can_fill()
        || join != (work == Work::Join)
        || st.target() != Some((body.header.sequence(), body.header.hash()))
        || child.is_some_and(|expected| {
            body.header
                .sequence()
                .checked_add(1)
                .and_then(|n| st.header(n).ok())
                .is_none_or(|h| h.hash() != expected)
        })
        || !allowed(
            join,
            c.waiting(st.through, at),
            !st.repair.is_empty(),
            optional,
        )
        || stop.load(Ordering::Acquire)
    {
        return Ok(false);
    }
    st.fill(&mut c, body)?;
    let published = join && st.pending.is_none();
    let traffic = c.traffic.clone();
    traffic
        .acquisition
        .get(work)
        .committed
        .fetch_add(1, Relaxed);
    drop(c);
    drop(state);
    if published {
        traffic.notifications.publish();
    }
    if work == Work::History {
        traffic.acquisition.useful_bytes.fetch_add(
            118 + body
                .rows
                .iter()
                .map(|(a, b)| (a.len() + b.len()) as u64)
                .sum::<u64>(),
            Relaxed,
        );
        traffic.acquisition.history_progress(true, Instant::now());
    }
    Ok(true)
}

// One history coordinator per process. Reserve an entire 8 MiB frame
// per minute, even on timeout. IP cooldown survives socket rotation.
#[derive(Default)]
struct Heavy {
    next: Option<Instant>,
    peers: std::collections::HashMap<std::net::IpAddr, Instant>,
}
impl Heavy {
    fn reserve(&mut self, addr: SocketAddr, now: Instant) -> bool {
        if self.next.is_some_and(|t| now < t) {
            return false;
        }
        self.peers.retain(|_, due| *due > now);
        if self.peers.contains_key(&addr.ip()) {
            return false;
        }
        self.peers.insert(addr.ip(), now + Duration::from_secs(300));
        self.next = Some(now + Duration::from_secs(60));
        true
    }
}
fn pack_on(
    session: &mut wire::Session,
    p: Plan,
    stats: &telemetry::acquisition::Acquisition,
    eligible: impl FnOnce() -> bool,
) -> Result<acquire::pack::Pack> {
    session.work = Some(Work::History);
    session.send(42, &acquire::pack::query(p.child.as_bytes()))?;
    stats.pack_starts.fetch_add(1, Relaxed);
    let until = Instant::now() + Duration::from_secs(5);
    loop {
        let (t, raw) = session.next_before(until)?;
        if t == 42 {
            stats.pack_bytes.fetch_add(raw.len() as u64, Relaxed);
            let result =
                acquire::pack::complete(&raw, p.child.as_bytes(), p.n, p.hash, session, || {
                    if !eligible() {
                        return false;
                    }
                    stats.supplements.fetch_add(1, Relaxed);
                    true
                });
            if result.is_err() {
                stats.discarded_bytes.fetch_add(raw.len() as u64, Relaxed);
            }
            return result;
        }
    }
}
#[test]
fn heavy_cooldown_survives_socket_rotation() {
    let mut heavy = Heavy::default();

    let start = Instant::now();
    let mut a: SocketAddr = "192.0.2.1:51235".parse().unwrap();
    assert!(heavy.reserve(a, start));
    a.set_port(2459);
    assert!(!heavy.reserve(a, start + Duration::from_secs(61)));
    assert!(heavy.reserve(a, start + Duration::from_secs(300)));
    assert!(!heavy.reserve(
        "192.0.2.2:51235".parse().unwrap(),
        start + Duration::from_secs(301)
    ));
}

// A large segment can span a ledger close. Yield without discarding the
// decoder stack only while live acquisition is the sole blocker. Replan
// without holding either lock across sleeps. Other blockers cancel at once.
fn decode_checkpoint(mut eligible: impl FnMut(&mut bool) -> bool, mut wait: impl FnMut()) -> bool {
    for turn in 0..=200 {
        let mut live_priority = false;
        if eligible(&mut live_priority) {
            return true;
        }
        if !live_priority || turn == 200 {
            return false;
        }
        wait();
    }
    false
}

pub(super) fn backfill(
    s: &Shared,
    routes: &mut [Routes],
    stop: &AtomicBool,
    discovery: &Discovery,
    packs: bool,
    source: Option<(network::xrpla::Config, std::path::PathBuf)>,
) -> Result<()> {
    let live = routes.first().map(|r| r.live.clone()).ok_or("collector")?;
    let traffic = live.lock().map_err(|_| "collector")?.traffic.clone();
    let stats = &traffic.acquisition;
    let mut pace = Pace::default();
    let random = RandomState::new();
    let mut last_discovery: Option<Instant> = None;
    let mut previous = Work::History;
    let mut cache = Vec::<acquire::Ledger>::new();
    let mut staged = Window::default();
    let mut provider = source.map(|cfg| network::xrpla::Provider::new(cfg, routes[0].log));
    let mut heavy = Heavy::default();
    while !stop.load(Ordering::Acquire) {
        if let Some(p) = provider.as_mut() {
            if let Some(reason) = stats.paused() {
                p.pause(reason);
            }
            p.report(stats);
        }
        let mut priority = false;
        let Some(
            target @ Plan {
                child: _,
                prefetch_floor,
                n,
                hash,
                work,
                floor,
            },
        ) = plan(s, &live, &mut priority)?
        else {
            if !priority {
                staged.0.clear();
                cache.clear();
            }
            let start = Instant::now();
            pause(750, stop, || false);
            if priority {
                stats
                    .get(Work::History)
                    .priority_ms
                    .fetch_add(start.elapsed().as_millis() as u64, Relaxed);
            }
            continue;
        };
        if previous != work {
            staged.0.clear();
            cache.clear();
            pace = Pace::default();
            previous = work;
        }
        let counts = stats.get(work);
        cache.retain(|l| (n.saturating_sub(2)..=n).contains(&l.header.sequence()));
        let mut batch = Batch::new(hash);
        let started = Instant::now();
        // A cached body still needs the exact current hash and every admission check.
        if let Some(pos) = cache.iter().position(|l| l.header.sequence() == n) {
            let body = cache.swap_remove(pos);
            if body.header.hash() != hash {
                counts.failure(Failure::Hash);
            } else if commit(s, &live, stop, &body, work)? {
                stats.cached.fetch_add(1, Relaxed);
                pace.retry(1, false, 0);
                continue;
            } else {
                cache.push(body);
                pause(750, stop, || false);
                continue;
            }
        }
        if let Some(ok) = staged.admit(target, Instant::now(), |body| {
            admit(s, &live, stop, body, work, Some(target.child))
        })? {
            if ok {
                pace.retry(1, false, 0);
            } else {
                pause(50, stop, || false);
            }
            continue;
        }
        let eligible = |priority: &mut bool| {
            !stop.load(Ordering::Acquire)
                && matches!(plan(s, &live, priority), Ok(Some(p)) if p.child==target.child && p.work==work)
        };
        let current = || eligible(&mut false);
        if work == Work::History
            && cache.is_empty()
            && let Some(provider) = provider.as_mut()
        {
            use network::xrpla::Step;
            provider.prefetch_floor = prefetch_floor.max(1);
            let decoding = provider.decoding(n);
            let checkpoint = || {
                if !decoding {
                    return current();
                }
                decode_checkpoint(eligible, || {
                    let start = Instant::now();
                    pause(50, stop, || false);
                    counts
                        .priority_ms
                        .fetch_add(start.elapsed().as_millis() as u64, Relaxed);
                })
            };
            match provider.step(n, hash, stats, checkpoint) {
                Step::Ready(body) => {
                    if staged
                        .push(
                            target.child,
                            body,
                            if provider.archive() {
                                &stats.archive_commits
                            } else {
                                &stats.rpc_commits
                            },
                            Instant::now(),
                            &stats.staged_peak,
                        )
                        .is_err()
                    {
                        routes[0].log.event(
                            Warn,
                            "XRPLA",
                            format_args!(
                                "Staging rejected ledger {n}. Provider disabled until restart"
                            ),
                        );
                        provider.quarantine();
                        stats.source_failures.fetch_add(1, Relaxed);
                    }
                    continue;
                }
                Step::Wait(ms) => {
                    pause(ms.min(100), stop, || false);
                    continue;
                }
                Step::Fallback => {
                    if stop.load(Ordering::Acquire)
                        || !matches!(plan(s,&live,&mut false)?,Some(p) if p.child==target.child && p.work==work)
                    {
                        continue;
                    }
                }
            }
        }
        if packs && work == Work::History && cache.is_empty() && pace.failures == 0 {
            let chosen = {
                let c = live.lock().map_err(|_| "collector")?;
                routes.iter_mut().find_map(|r| {
                    let session = r.session.as_mut()?;
                    let addr = session.stream.get_ref().0.peer_addr().ok()?;
                    let now = Instant::now();
                    (session.deadline.saturating_duration_since(now) > Duration::from_secs(10)
                        && c.peers.recently_serves(addr, n)
                        && c.peers.recently_serves(addr, n.checked_add(1)?)
                        && heavy.reserve(addr, now))
                    .then_some((r, addr))
                })
            };
            if let Some((r, addr)) = chosen {
                if stop.load(Ordering::Acquire)
                    || !matches!(plan(s,&live,&mut false)?,Some(p) if p.child==target.child && p.work==work)
                {
                    continue;
                }
                let session = r.session.as_mut().ok_or("lost warm route")?;
                let result = counts.attempt(|| pack_on(session, target, stats, current));
                session.request_result(result.is_ok());
                counts.finish(started.elapsed(), result.is_err());
                match result {
                    Ok(pack) => {
                        stats.state_bytes.fetch_add(pack.state_bytes, Relaxed);
                        let mut child = target.child;
                        for l in pack.bodies {
                            let hash = l.header.hash();
                            let seq = l.header.sequence();
                            if staged
                                .push(
                                    child,
                                    l,
                                    if pack.mixed && seq == target.n {
                                        &stats.mixed_commits
                                    } else {
                                        &stats.pack_commits
                                    },
                                    Instant::now(),
                                    &stats.staged_peak,
                                )
                                .is_err()
                            {
                                stats.source_failures.fetch_add(1, Relaxed);
                                break;
                            }
                            child = hash;
                        }
                    }
                    Err(_) => {
                        r.session = None;
                        live.lock().map_err(|_| "collector")?.peers.outcome(
                            addr,
                            false,
                            started.elapsed(),
                        );
                        stats.source_failures.fetch_add(1, Relaxed);
                        stats.history_progress(false, Instant::now());
                        let delay = pace.retry(0, true, random.hash_one(started));
                        wait(counts, delay, true, stop, || {
                            lock(s).is_ok_and(|state| {
                                state.native.as_ref().is_some_and(|st| st.pending.is_some())
                            })
                        });
                    }
                }
                continue;
            }
        }
        let mut size = width(routes.len(), pace.wins, n, floor);
        for l in &cache {
            size = size.min((n - l.header.sequence()) as usize);
        }
        let mut delegate = false;
        let uncovered;
        {
            let mut c = live.lock().map_err(|_| "collector")?;
            let at = Instant::now();
            uncovered = work == Work::History && c.peers.providers(n) == 0;
            routes.sort_by_key(|r| c.peers.history_rank(&r.peers, n, at));
            if work == Work::History && c.peers.history_rank(&routes[0].peers, n, at) != 0 {
                delegate = c.peers.providers(n) > 0;
                if pace.failures >= 2
                    && last_discovery
                        .is_none_or(|t| at.duration_since(t) >= Duration::from_secs(60))
                    && let Some(addr) = c.peers.claim(Some(n))
                {
                    last_discovery = Some(at);
                    let lane = &mut routes[0];
                    lane.cursor = lane.peers.len();
                    lane.peers.push(addr);
                    lane.session = None;
                    stats.discovered.fetch_add(1, Relaxed);
                }
            }
            let available = routes
                .iter()
                .take_while(|r| c.peers.history_rank(&r.peers, n, at) < 3)
                .count();
            // An all-cooling round still allows the existing primary fallback.
            size = size.min(available.max(1));
        }
        require(size > 0, "empty history plan")?;
        if delegate {
            size = 1;
        }
        let mut borrowed = false;
        if delegate && let Some(result) = discovery.offer(n, hash, Duration::from_millis(175)) {
            borrowed = true;
            let result = counts.attempt(|| result);
            batch.accept(0, result, counts, &mut cache, |l| {
                commit(s, &live, stop, l, work)
            })?;
        } else {
            if delegate
                && (stop.load(Ordering::Acquire)
                    || !matches!(plan(s,&live,&mut false)?,Some(p) if p.n==n && p.work==work && p.hash==hash))
            {
                continue;
            }
            ordered(
                &mut routes[..size],
                |i, r| counts.attempt(|| fetch(r, n - i as u32, (i == 0).then_some(hash), work)),
                |i, result| {
                    batch.accept(i, result, counts, &mut cache, |l| {
                        commit(s, &live, stop, l, work)
                    })
                },
            )?;
        }
        counts.finish(started.elapsed(), batch.failed.is_some());
        let jitter = random.hash_one(started);
        let delay = pace.retry(batch.committed, batch.failed.is_some(), jitter);
        if let Some((i, reason)) = batch.failed {
            if work == Work::History && batch.committed == 0 {
                stats.history_progress(false, Instant::now());
            }
            // Keep healthy prefixes in place. Only demote the route that failed.
            if !borrowed
                && reason == Failure::Hash
                && let Some(session) = &routes[i].session
                && let Ok(addr) = session.stream.get_ref().0.peer_addr()
            {
                live.lock()
                    .map_err(|_| "collector")?
                    .peers
                    .outcome(addr, false, started.elapsed());
            }
            if !borrowed {
                routes[i].session = None;
                routes[i..].rotate_left(1);
            }
            routes[0].log.event(
                Info,
                "InboundLedger",
                format_args!(
                    "{} fetch incomplete ({}), {} of {size} committed, retry in {delay} ms",
                    work.name(),
                    reason.name(),
                    batch.committed
                ),
            );
        }
        wait(counts, delay, batch.failed.is_some(), stop, || {
            work == Work::History
                && lock(s)
                    .is_ok_and(|state| state.native.as_ref().is_some_and(|st| st.pending.is_some()))
        });
        if uncovered {
            stats
                .no_coverage_ms
                .fetch_add(started.elapsed().as_millis() as u64, Relaxed);
        }
    }
    Ok(())
}

pub(super) fn wait(
    c: &Counts,
    delay: u64,
    failed: bool,
    stop: &AtomicBool,
    interrupt: impl FnMut() -> bool,
) {
    let started = Instant::now();
    if failed {
        c.delay_ms.store(delay, Relaxed);
    }
    pause(delay, stop, interrupt);
    if failed {
        c.delay_ms.store(0, Relaxed);
        c.backoff_ms
            .fetch_add(started.elapsed().as_millis() as u64, Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoder_resumes_only_after_transient_live_work() {
        for allowed in [false, true] {
            let mut rounds = 0;
            let mut sleeps = 0;
            assert_eq!(
                decode_checkpoint(
                    |priority| {
                        rounds += 1;
                        *priority = rounds <= 3;
                        !*priority && allowed
                    },
                    || sleeps += 1
                ),
                allowed
            );
            assert_eq!(sleeps, 3);
        }
        assert!(!decode_checkpoint(
            |_| false,
            || panic!("non-live blocker must cancel")
        ));
        let mut sleeps = 0;
        assert!(!decode_checkpoint(
            |priority| {
                *priority = true;
                false
            },
            || sleeps += 1
        ));
        assert_eq!(sleeps, 200);
    }
    #[test]
    fn observer_job_has_one_owner() {
        let d = Discovery::default();
        let hash = xrplite::RawLedgerHeader::try_from(&[0u8; 118][..])
            .unwrap()
            .hash();
        assert!(d.offer(9, hash, Duration::ZERO).is_none());
        assert!(d.claim(9).is_none());
        std::thread::scope(|scope| {
            let job = scope.spawn(|| d.offer(10, hash, Duration::from_secs(3)));
            let start = Instant::now();
            while d.wanted.load(Ordering::Acquire) == 0 && start.elapsed() < Duration::from_secs(2)
            {
                std::thread::yield_now();
            }
            assert!(d.claim(9).is_none());
            let request = d.claim(10).unwrap();
            assert_eq!(request.hash, hash);
            assert!(d.claim(10).is_none());
            assert!(request.reply.send(Err("observer failure".into())).is_ok());
            assert!(job.join().unwrap().unwrap().is_err());
        });
    }

    #[test]
    fn disabled_optional_history_preserves_joins_and_repairs() {
        assert!(!allowed(false, 0, false, false));
        assert!(allowed(true, 3, false, false));
        assert!(!allowed(true, 0, true, false));
    }
    #[test]
    fn recovery_comparison() {
        let mut pace = Pace::default();
        let mut old = 750_u64;
        for n in 0..6 {
            old = (old * 2).min(30000);
            let base = (750_u64 << (n + 1)).min(25000);
            assert_eq!(pace.retry(0, true, base / 5), base + base / 5);
        }
        let recovery = |mut d: u64, f: fn(u64) -> u64| {
            let (mut n, mut ms) = (0, 0);
            while d > 750 {
                ms += d;
                n += 1;
                d = f(d);
            }
            (n, ms)
        };
        assert_eq!(recovery(old, |d| (d - 100).max(750)), (293, 4512200));
        assert_eq!(recovery(old, |d| (d / 2).max(750)), (6, 59062));
        for i in 0..1000 {
            assert!((25000..=30000).contains(&pace.retry(0, true, i * 789)));
        }
        assert_eq!(pace.retry(1, false, 0), 750);
        for i in 0..100 {
            assert!((1500..=1800).contains(&pace.retry(0, true, i)));
            assert_eq!(pace.retry(1, false, i), 750);
        }
        pace.wins = 8;
        assert_eq!(pace.retry(1, true, 123), 750);
        assert_eq!(width(3, pace.wins, 50, 0), 2);
        pace.retry(2, false, 0);
        pace.retry(2, false, 0);
        assert_eq!(width(3, pace.wins, 50, 0), 3);
    }

    #[test]
    fn inline_retries_do_not_require_writer_sleep() {
        let at = Instant::now();
        let c = Counts::default();
        let mut timer = Inline::default();
        let delay = timer.failed(at, &c);
        assert!((2000..=2400).contains(&delay));
        assert!(!timer.ready(at + Duration::from_millis(1999), &c));
        let later = at + Duration::from_millis(delay);
        assert!(timer.ready(later, &c));
        assert_eq!(c.backoff_ms.load(Relaxed), delay);
        assert_eq!(c.delay_ms.load(Relaxed), 0);
        timer.committed();
        assert!((2000..=2400).contains(&timer.failed(later, &c)));
    }

    #[test]
    fn shutdown_and_join_interrupt_backoff() {
        let stop = AtomicBool::new(false);
        let mut slept = Duration::ZERO;
        sleep_until(30000, &stop, || true, |step| slept += step);
        assert_eq!(slept, Duration::from_secs(1));
        sleep_until(
            30000,
            &stop,
            || false,
            |step| {
                slept += step;
                stop.store(true, Ordering::Release);
            },
        );
        assert_eq!(slept, Duration::from_millis(1050));
    }

    #[test]
    fn slow_sibling_cannot_hold_ready_parent() {
        let (tx, rx) = std::sync::mpsc::channel();
        let mut accepted = vec![];
        ordered(
            &mut [None, Some(rx)],
            |i, slot| {
                if let Some(rx) = slot {
                    rx.recv_timeout(Duration::from_secs(3)).unwrap();
                }
                i
            },
            |i, value| {
                if i == 0 {
                    tx.send(()).unwrap();
                }
                accepted.push(value);
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(accepted, [0, 1]);
    }

    fn ledger(n: u32, parent: Option<LedgerHash>) -> acquire::Ledger {
        let mut raw = [0; 118];
        raw[..4].copy_from_slice(&n.to_be_bytes());
        if let Some(h) = parent {
            raw[12..44].copy_from_slice(h.as_bytes());
        }
        acquire::Ledger {
            header: raw.as_slice().try_into().unwrap(),
            rows: vec![],
        }
    }

    #[test]
    fn rolling_window_requires_exact_unexpired_child() {
        let t = Instant::now();
        let counter = Counter::default();
        let mut w = Window::default();
        let a = ledger(8, None);
        let b = ledger(9, Some(a.header.hash()));
        let child = ledger(10, Some(b.header.hash())).header.hash();
        let p = Plan {
            n: 9,
            hash: b.header.hash(),
            child,
            work: Work::History,
            prefetch_floor: 1,
            floor: 0,
        };
        w.push(child, b, &counter, t, &counter).unwrap();
        assert!(
            w.push(child, ledger(7, None), &counter, t, &counter)
                .is_err()
        );
        w.push(p.hash, a, &counter, t, &counter).unwrap();
        assert_eq!(w.admit(p, t, |_| Ok(false)).unwrap(), Some(false));
        assert_eq!(w.0.len(), 2);
        let before = counter.load(Relaxed);
        assert_eq!(w.admit(p, t, |_| Ok(true)).unwrap(), Some(true));
        assert_eq!(counter.load(Relaxed), before + 1);
        assert!(w.take(p, t).is_none());
        w.push(
            child,
            ledger(9, Some(ledger(8, None).header.hash())),
            &counter,
            t,
            &counter,
        )
        .unwrap();
        assert!(w.take(p, t + Duration::from_secs(10)).is_none());
    }
    #[test]
    fn partial_batch_preserves_suffix_without_crossing_hole() {
        let counts = Counts::default();
        let mut cache = vec![];
        let tail = ledger(10, None);
        let middle = ledger(11, Some(tail.header.hash()));
        let head = ledger(12, Some(middle.header.hash()));
        let mut batch = Batch::new(head.header.hash());
        batch
            .accept(0, Ok(head), &counts, &mut cache, |_| Ok(true))
            .unwrap();
        batch
            .accept(
                1,
                Err(wire::Timeout.into()),
                &counts,
                &mut cache,
                |_| panic!(),
            )
            .unwrap();
        batch
            .accept(2, Ok(tail), &counts, &mut cache, |_| panic!())
            .unwrap();
        assert_eq!(batch.committed, 1);
        assert_eq!(batch.failed, Some((1, Failure::Timeout)));
        assert_eq!(cache.len(), 1);
        let mut next = Batch::new(batch.expected);
        next.accept(0, Ok(middle), &counts, &mut cache, |_| Ok(true))
            .unwrap();
        assert_eq!(next.expected, cache[0].header.hash());
        next.accept(1, Ok(ledger(9, None)), &counts, &mut cache, |_| panic!())
            .unwrap();
        assert_eq!(next.failed, Some((1, Failure::Hash)));
    }

    #[test]
    fn live_work_arriving_after_launch_and_repairs() {
        for (join, repairing, permitted) in [
            (false, false, false),
            (true, false, true),
            (true, true, false),
            (false, true, false),
        ] {
            let body = ledger(15, None);
            let mut batch = Batch::new(body.header.hash());
            let mut cache = vec![];
            assert!(allowed(join, 0, false, true));
            batch
                .accept(0, Ok(body), &Counts::default(), &mut cache, |_| {
                    Ok(allowed(join, 1, repairing, true))
                })
                .unwrap();
            assert_eq!(batch.committed, usize::from(permitted));
            assert_eq!(cache.len(), usize::from(!permitted));
            assert!(batch.failed.is_none());
        }
    }

    #[test]
    fn range_hints_never_override_cooldown() {
        let mut b = peer::Book::default();
        let addrs = [
            "1.1.1.1:51235".parse().unwrap(),
            "8.8.8.8:51235".parse().unwrap(),
        ];
        b.range(addrs[0], 1, 100);
        b.range(addrs[1], 101, 200);
        assert_eq!(b.history_rank(&addrs, 99, Instant::now()), 0);
        b.outcome(addrs[0], false, Duration::ZERO);
        let now = Instant::now();
        assert_eq!(b.history_rank(&addrs[..1], 99, now), 3);
        assert_eq!(b.history_rank(&addrs, 99, now), 2);
        assert_eq!(b.history_rank(&addrs, 99, now + Duration::from_secs(3)), 0);
        assert_eq!(
            b.history_rank(&addrs, 99, now + Duration::from_secs(121)),
            1
        );
    }
}
