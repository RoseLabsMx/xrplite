//! Strict, bounded subset of xrpl.proto. No compression or relaying.
use crate::*;
use std::sync::{
    Arc,
    atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed},
};
use telemetry::{
    acquisition::{Acquisition, Work},
    hints::{Hint, Source},
};
use xrplite::evidence::{Manifest, Validation};
pub fn var(out: &mut Vec<u8>, mut n: u32) {
    while n >= 128 {
        out.push(n as u8 | 128);
        n >>= 7;
    }
    out.push(n as u8);
}
pub fn number(out: &mut Vec<u8>, id: u8, n: u32) {
    out.push(id << 3);
    var(out, n)
}
pub fn bytes(out: &mut Vec<u8>, id: u8, v: &[u8]) {
    out.push(id << 3 | 2);
    var(out, v.len() as u32);
    out.extend_from_slice(v)
}
fn take(raw: &mut &[u8]) -> Result<u64> {
    let mut n = 0;
    for shift in (0..=63).step_by(7) {
        let (&b, rest) = raw.split_first().ok_or("short integer")?;
        *raw = rest;
        require(
            (shift < 63 || b <= 1) && (shift == 0 || b != 0),
            "invalid integer",
        )?;
        n |= u64::from(b & 127) << shift;
        if b < 128 {
            return Ok(n);
        }
    }
    Err("overflow".into())
}
#[derive(Default)]
pub struct Fields<'a> {
    nums: [Option<u64>; 9],
    data: [Option<&'a [u8]>; 9],
    pub many: Vec<&'a [u8]>,
}
impl<'a> Fields<'a> {
    // Digits in schema identify scalar and byte fields respectively.
    pub fn parse(raw: &'a [u8], nums: &[usize], data: &[usize], repeat: usize) -> Result<Self> {
        Self::limited(raw, nums, data, repeat, 4096)
    }
    pub fn pack(raw: &'a [u8]) -> Result<Self> {
        Self::limited(raw, &[1, 2], &[4], 6, 17408)
    }
    fn limited(
        mut raw: &'a [u8],
        nums: &[usize],
        data: &[usize],
        repeat: usize,
        limit: usize,
    ) -> Result<Self> {
        let mut f = Self::default();
        while !raw.is_empty() {
            let k = take(&mut raw)?;
            let i = usize::try_from(k >> 3)?;
            require((1..9).contains(&i), "unknown protobuf field")?;
            match k & 7 {
                0 if nums.contains(&i) => require(
                    f.nums[i].replace(take(&mut raw)?).is_none(),
                    "repeated scalar",
                )?,
                2 if data.contains(&i) || i == repeat => {
                    let len = usize::try_from(take(&mut raw)?)?;
                    let (v, rest) = raw.split_at_checked(len).ok_or("short field")?;
                    raw = rest;
                    if i == repeat {
                        require(f.many.len() < limit, "repetition limit")?;
                        f.many.push(v)
                    } else {
                        require(f.data[i].replace(v).is_none(), "repeated bytes")?
                    }
                }
                _ => return Err("unexpected wire type".into()),
            }
        }
        Ok(f)
    }
    pub fn num(&self, i: usize) -> Result<Option<u32>> {
        Ok(self.nums[i].map(u32::try_from).transpose()?)
    }
    pub fn get(&self, i: usize) -> Result<&'a [u8]> {
        self.data[i].ok_or_else(|| "missing bytes".into())
    }
    pub fn has(&self, i: usize) -> bool {
        self.data[i].is_some()
    }
}
// Preserve partially read overlay frames across short idle service slices.
#[derive(Default)]
struct Frame {
    header: [u8; 6],
    data: Vec<u8>,
    used: usize,
}
impl Frame {
    fn ledger_in_progress(&self) -> bool {
        self.used >= 6 && u16::from_be_bytes([self.header[4], self.header[5]]) == 32
    }
    fn read(&mut self, r: &mut impl Read, left: &mut usize) -> Result<(u16, Vec<u8>)> {
        loop {
            if self.used == 6 && self.data.is_empty() {
                let n = u32::from_be_bytes(self.header[..4].try_into()?) as usize;
                require(
                    (1..=8 * 1024 * 1024).contains(&n),
                    "compressed or oversized frame",
                )?;
                *left = left.checked_sub(n + 6).ok_or("session byte limit")?;
                self.data.resize(n, 0);
            }
            if self.used == 6 + self.data.len() {
                let t = u16::from_be_bytes([self.header[4], self.header[5]]);
                self.used = 0;
                return Ok((t, std::mem::take(&mut self.data)));
            }
            let dst = if self.used < 6 {
                &mut self.header[self.used..]
            } else {
                &mut self.data[self.used - 6..]
            };
            let n = r.read(dst)?;
            require(n != 0, "closed peer")?;
            self.used += n;
        }
    }
}
// Cache only the result of parsing and checking an exact signed byte string.
// Never cache eligibility, receipt time, master resolution or a vote decision.
#[derive(Default)]
struct Signatures {
    slots: std::sync::Mutex<std::collections::BTreeMap<u8, (Vec<u8>, Validation)>>,
}
impl Signatures {
    fn verify(&self, raw: &[u8]) -> Option<(Validation, bool)> {
        if raw.len() > Validation::MAX_BYTES {
            return None;
        }
        let index = sha2::Sha256::digest(raw)[0];
        if let Ok(slots) = self.slots.lock()
            && let Some((prior, v)) = slots.get(&index)
            && prior == raw
        {
            return Some((v.clone(), true));
        }
        let v = Validation::verify(raw).ok()?;
        if let Ok(mut slots) = self.slots.lock() {
            slots.insert(index, (raw.to_vec(), v.clone()));
        }
        Some((v, false))
    }
}
#[test]
fn signature_reuse() {
    let cache = Signatures::default();
    let raw = include_bytes!("../../../tests/fixtures/109037289.val");
    assert!(!cache.verify(raw).unwrap().1);
    let start = Instant::now();
    for _ in 0..256 {
        assert!(cache.verify(raw).unwrap().1);
    }
    let cached = start.elapsed();
    let start = Instant::now();
    for _ in 0..256 {
        Validation::verify(raw).unwrap();
    }
    eprintln!(
        "256 repeated signatures cached {cached:?}, independent {:?}",
        start.elapsed()
    );
    let mut changed = raw.to_vec();
    changed[8] ^= 1;
    assert!(cache.verify(&changed).is_none());
    assert!(cache.verify(&vec![0; Validation::MAX_BYTES + 1]).is_none());
}
#[derive(Default)]
pub struct Stats {
    traffic: Option<Arc<Traffic>>,
    pub live: Option<live::Shared>,
    frames: u32,
    pings: u32,
    validations: u32,
    manifests: u32,
    rejected_validations: u32,
    rejected_manifests: u32,
    list_blobs: u32,
    pub slot: u64,
    status_seq: Option<(u32, Instant)>,
    accepted: Option<(u32, [u8; 32], Instant)>,
    validation_seq: Option<u32>,
}
impl std::fmt::Display for Stats {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Unanchored session slot {} received {} frames, {} pings, {} validation signatures, {} manifests, {} list blobs. Rejected {} validations and {} manifests",
            self.slot,
            self.frames,
            self.pings,
            self.validations,
            self.manifests,
            self.list_blobs,
            self.rejected_validations,
            self.rejected_manifests
        )?;
        if let Some((n, _)) = self.status_seq {
            write!(f, ". Last peer status ledger {n}")?;
        }
        if let Some(n) = self.validation_seq {
            write!(f, ". Last relayed validation ledger {n}")?;
        }
        Ok(())
    }
}
impl Stats {
    // A rolling accounting window is not a new connection. Preserve only
    // live scheduling hints on that socket, with their original receipt times.
    fn reset_window(&mut self, live: bool) {
        *self = Self {
            slot: self.slot,
            traffic: self.traffic.take(),
            live: self.live.take(),
            status_seq: self.status_seq.filter(|_| live),
            accepted: self.accepted.filter(|_| live),
            ..Self::default()
        };
    }
    // Only the initial direct request may wait longer for a peer still
    // reporting the parent. Freeze the deadline before reading any frames.
    fn announcement_budget(&self, n: u32, direct: bool, now: Instant) -> Duration {
        if direct
            && self.status_seq.is_some_and(|(seq, at)| {
                seq.checked_add(1) == Some(n)
                    && now.saturating_duration_since(at) < Duration::from_secs(8)
            })
        {
            Duration::from_millis(300)
        } else {
            Duration::from_millis(90)
        }
    }
    pub fn announced(&self, n: u32, hash: &[u8; 32]) -> bool {
        self.accepted.is_some_and(|(seq, h, t)| {
            n == seq && hash == &h && t.elapsed() < Duration::from_secs(5)
        })
    }
    fn status(&mut self, b: &[u8], source: SocketAddr) -> Result<()> {
        let f = Fields::parse(b, &[1, 2, 3, 6, 7, 8], &[4, 5], 0)?;
        for i in [4, 5] {
            if f.has(i) {
                require(f.get(i)?.len() == 32, "invalid status hash")?;
            }
        }
        let seq = f.num(3)?.filter(|_| f.has(4));
        // neACCEPTED_LEDGER or neSWITCHED_LEDGER on this socket. Range
        // advertisements and relayed validations alone are not a hit.
        self.accepted = match (seq, f.num(2).ok().flatten()) {
            (Some(n), Some(2 | 3)) => Some((n, f.get(4)?.try_into()?, Instant::now())),
            _ => None,
        };
        if let Some(n) = seq {
            self.status_seq = Some((n, Instant::now()));
        }
        if let Some(live) = &self.live {
            let mut c = live.lock().map_err(|_| "peer book")?;
            c.peers.seen(source);
            if let (Some(first), Some(last)) = (f.num(7)?, f.num(8)?) {
                c.peers.range(source, first, last);
            }
            if let Some(seq) = seq {
                let log = c.log;
                let notice = c.hints.record(
                    Source::Status,
                    Hint {
                        slot: self.slot,
                        seq,
                        at: Instant::now(),
                        signer_resolved: None,
                    },
                );
                drop(c);
                if let Some(n) = notice {
                    n.log(log);
                }
            }
        }
        Ok(())
    }
    fn validations<'a>(
        &mut self,
        frames: impl IntoIterator<Item = &'a [u8]>,
        clock: fn() -> Result<u32>,
    ) -> Result<()> {
        let start = Instant::now();
        let mut votes = Vec::new();
        let mut hits = 0;
        // A malformed suffix must not discard earlier signed observations.
        let parsed: Result<()> = (|| {
            for b in frames {
                let raw = Fields::parse(b, &[], &[1], 0)?.get(1)?;
                let verified = if let Some(traffic) = &self.traffic {
                    traffic.signatures.verify(raw)
                } else {
                    Validation::verify(raw).ok().map(|v| (v, false))
                };
                let Some((v, cached)) = verified else {
                    self.rejected_validations += 1;
                    continue;
                };
                self.validations += 1;
                if v.is_full() && v.current(clock()?, clock()?) {
                    self.validation_seq = Some(v.sequence());
                    hits += u64::from(cached);
                    votes.push((v, raw));
                }
            }
            Ok(())
        })();
        if !votes.is_empty()
            && let Some(c) = &self.live
        {
            let checked = Instant::now();
            // Reserve the entire group or keep it local. Never wait for the
            // collector under the queue lock or exceed the journal frame cap.
            let mut queued = false;
            if let Some(t) = &self.traffic {
                let mut pending = t.pending_votes.lock().map_err(|_| "vote queue")?;
                if pending.len() + votes.len() <= 64 {
                    pending.extend(votes.iter().map(|(v, b)| (v.clone(), b.to_vec())));
                    queued = true;
                }
            }
            let mut collector = c.lock().map_err(|_| "live evidence lock")?;
            let acquired = Instant::now();
            let seen = clock()?;
            if let Some(t) = &self.traffic {
                let batch = std::mem::take(&mut *t.pending_votes.lock().map_err(|_| "vote queue")?);
                collector
                    .receive_group(batch.iter().map(|(v, b)| (v.clone(), b.as_slice())), seen)?;
            }
            if !queued {
                collector.receive_group(votes.iter().cloned(), seen)?;
            }
            let stats = &collector.traffic;
            stats.vote_frames.fetch_add(votes.len() as u64, Relaxed);
            stats.vote_hits.fetch_add(hits, Relaxed);
            stats
                .verify_ns
                .fetch_add((checked - start).as_nanos() as u64, Relaxed);
            stats
                .lock_ns
                .fetch_add((acquired - checked).as_nanos() as u64, Relaxed);
            stats
                .collect_ns
                .fetch_add(acquired.elapsed().as_nanos() as u64, Relaxed);
            let log = collector.log;
            let mut notices = Vec::new();
            for (v, _) in votes {
                let seq = v.sequence();
                let signer_resolved = (seq < anchor::HEIGHT)
                    .then(|| collector.history.resolve(&v, seen, seen).is_ok());
                if let Some(n) = collector.hints.record(
                    Source::Validation,
                    Hint {
                        slot: self.slot,
                        seq,
                        at: Instant::now(),
                        signer_resolved,
                    },
                ) {
                    notices.push(n);
                }
            }
            drop(collector);
            for n in notices {
                n.log(log);
            }
        }
        parsed
    }
    fn handle(&mut self, t: u16, b: &[u8], clock: fn() -> Result<u32>) -> Result<Option<Vec<u8>>> {
        match t {
            3 => {
                let p = Fields::parse(b, &[1, 2], &[], 0)?;
                match p.num(1)? {
                    Some(0) => {
                        let mut pong = vec![8, 1];
                        if let Some(seq) = p.num(2)? {
                            number(&mut pong, 2, seq)
                        }
                        self.pings += 1;
                        return Ok(Some(pong));
                    }
                    Some(1) => (),
                    _ => return Err("ping type".into()),
                }
            }
            41 => self.validations([b], clock)?,
            2 => {
                for entry in Fields::parse(b, &[], &[], 1)?.many {
                    let f = Fields::parse(entry, &[], &[1], 0)?;
                    if let Ok(m) = Manifest::verify(f.get(1)?) {
                        if let Some(c) = &self.live {
                            c.lock()
                                .map_err(|_| "live evidence lock")?
                                .receive_manifest(&m, clock()?, f.get(1)?)?;
                        }
                        self.manifests += 1
                    } else {
                        self.rejected_manifests += 1;
                    }
                }
            }
            56 => {
                let f = Fields::parse(b, &[1], &[2], 3)?;
                require(
                    f.num(1)? == Some(2) && !f.get(2)?.is_empty(),
                    "list version",
                )?;
                for entry in f.many {
                    let blob = Fields::parse(entry, &[], &[1, 2, 3], 0)?;
                    require(
                        !blob.get(2)?.is_empty() && !blob.get(3)?.is_empty(),
                        "empty list",
                    )?;
                    self.list_blobs += 1;
                }
            }
            _ => (), // Unused types remain opaque.
        }
        Ok(None)
    }
}
// Only socket deadlines may trigger prompt failover. A storage error during
// validation processing can also be an io::Error and must never qualify.
#[derive(Debug)]
pub struct Timeout;
impl std::fmt::Display for Timeout {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("peer timeout")
    }
}
impl std::error::Error for Timeout {}
pub fn transport<T>(r: Result<T>) -> Result<T> {
    r.map_err(|e| {
        if e.downcast_ref::<io::Error>().is_some_and(|err| {
            matches!(
                err.kind(),
                io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
            )
        }) {
            Timeout.into()
        } else {
            e
        }
    })
}

#[derive(Default)]
pub struct Traffic {
    pub upstream: Arc<std::sync::Mutex<upstream::Status>>,
    pub runtime: telemetry::runtime::Runtime,
    signatures: Signatures,
    pending_votes: std::sync::Mutex<Vec<(Validation, Vec<u8>)>>,
    pub preclose_seen: AtomicU64,
    pub preclose_hit: AtomicU64,
    pub preclose_saved: AtomicU64,
    pub early_body_attempts: AtomicU64,
    pub early_body_reused: AtomicU64,
    pub early_attempts: AtomicU64,
    pub early_reused: AtomicU64,
    pub vote_frames: AtomicU64,
    pub vote_hits: AtomicU64,
    pub verify_ns: AtomicU64,
    pub lock_ns: AtomicU64,
    pub collect_ns: AtomicU64,
    pub acquisition: Acquisition,
    pub notifications: rpc::server::Signals,
    pub latency: telemetry::latency::Latency,
    pub periodic: std::sync::Mutex<String>,
    pub sessions: AtomicUsize,
    pub received: AtomicU64,
    pub sent: AtomicU64,
    pub requests: AtomicU64,
}
struct Connection(Arc<Traffic>);
impl Connection {
    fn new(traffic: Arc<Traffic>) -> Self {
        traffic.sessions.fetch_add(1, Relaxed);
        Self(traffic)
    }
}
impl Drop for Connection {
    fn drop(&mut self) {
        self.0.sessions.fetch_sub(1, Relaxed);
    }
}
// Never grant catch-up credits after a stall. A live request never takes
// the history mutex, but still observes the per-session interval.
fn pace_request(
    session: &mut Instant,
    shared: Option<&mut Option<Instant>>,
    now: impl Fn() -> Instant,
    sleep: impl Fn(Duration),
) {
    let due = shared
        .as_deref()
        .copied()
        .flatten()
        .unwrap_or(*session)
        .max(*session);
    let mut at = now();
    while at < due {
        sleep(due - at);
        at = now();
    }
    if let Some(next) = shared {
        *next = Some(at + Duration::from_millis(85));
    }
    *session = at + Duration::from_millis(125);
}

#[derive(Default)]
struct ResponseWindow {
    ms: [u64; 16],
    next: usize,
}
impl ResponseWindow {
    fn silence(&self, body: bool) -> Duration {
        let peak = self.ms.iter().copied().max().unwrap_or_default();
        Duration::from_millis((peak * 3 + 100).clamp(if body { 750 } else { 500 }, 1500))
    }
    fn observe(&mut self, elapsed: Duration) {
        self.ms[self.next] = elapsed.as_millis().clamp(1, 5000) as u64;
        self.next = (self.next + 1) % self.ms.len();
    }
    fn median_ms(&self) -> Option<u64> {
        let mut values = self.ms;
        values.sort_unstable();
        let start = values.partition_point(|&v| v == 0);
        let count = values.len() - start;
        (count >= 3).then(|| values[start + count / 2])
    }
    fn budget(&self, body: bool) -> Duration {
        if self.ms[7] == 0 {
            return Duration::from_secs(5);
        }
        let peak = self.ms.iter().copied().max().unwrap_or(5000);
        Duration::from_millis((peak * 4 + 250).clamp(if body { 3000 } else { 1500 }, 5000))
    }
}
#[test]
fn route_median_needs_multiple_replies() {
    let mut window = ResponseWindow::default();
    for ms in [200, 5000] {
        window.observe(Duration::from_millis(ms));
        assert_eq!(window.median_ms(), None);
    }
    window.observe(Duration::from_millis(100));
    assert_eq!(window.median_ms(), Some(200));
}
#[test]
fn silence_limit_tracks_peak_but_preserves_transfer_budget() {
    let mut w = ResponseWindow::default();
    assert_eq!(w.silence(false), Duration::from_millis(500));
    assert_eq!(w.silence(true), Duration::from_millis(750));
    w.observe(Duration::from_millis(300));
    assert_eq!(w.silence(true), Duration::from_millis(1000));
    w.observe(Duration::from_secs(2));
    assert_eq!(w.silence(true), Duration::from_millis(1500));
    assert_eq!(w.budget(true), Duration::from_secs(5));
    for _ in 0..16 {
        w.observe(Duration::from_millis(80));
    }
    assert_eq!(w.silence(true), Duration::from_millis(750));
    assert_eq!(w.budget(true), Duration::from_secs(3));
}
#[test]
fn conservative_deadlines() {
    let mut w = ResponseWindow::default();
    for _ in 0..8 {
        assert_eq!(w.budget(false), Duration::from_secs(5));
        w.observe(Duration::from_millis(135));
    }
    assert_eq!(w.budget(false), Duration::from_millis(1500));
    assert_eq!(w.budget(true), Duration::from_secs(3));
    w.observe(Duration::from_secs(2));
    assert_eq!(w.budget(false), Duration::from_secs(5));
    for _ in 0..16 {
        w.observe(Duration::from_millis(500));
    }
    assert_eq!(w.budget(false), Duration::from_millis(2250));
}

mod preclose;
pub use preclose::Preclose;

pub struct Session {
    preclose: Option<Preclose>,
    responses: [ResponseWindow; 3],
    // Consumed once per live batch. Many requests for one large tree
    // must never count as several consecutive slow ledgers.
    peak_reply: Option<Duration>,
    connection: Option<Connection>,
    pub stream: peer::Stream,
    pub deadline: Instant,
    window: Instant,
    frame: Frame,
    next_request: Instant,
    pub work: Option<Work>,
    pub deep_live: bool,
    pub limit_silence: bool,
    left: usize,
    pub stats: Stats,
}
impl Session {
    pub fn new(mut stream: peer::Stream, seconds: u64) -> Self {
        let deadline = Instant::now() + Duration::from_secs(seconds);
        stream.get_mut().1 = deadline;
        Self {
            stream,
            responses: Default::default(),
            peak_reply: None,
            preclose: None,
            connection: None,
            deadline,
            window: deadline,
            frame: Frame::default(),
            next_request: Instant::now(),
            work: None,
            deep_live: false,
            limit_silence: false,
            left: 96 * 1024 * 1024,
            stats: Stats::default(),
        }
    }
    pub fn reply_budget(&self, kind: u32) -> Duration {
        if self.work == Some(Work::Live)
            && let Some(window) = self.responses.get(kind as usize)
        {
            return window.budget(kind == 1);
        }
        Duration::from_secs(5)
    }
    pub fn reply_start(&self, kind: u32, sent: Instant) -> Option<Instant> {
        if self.limit_silence && self.work == Some(Work::Live) {
            return self
                .responses
                .get(kind as usize)
                .map(|w| sent + w.silence(kind == 1));
        }
        None
    }
    pub fn next_reply_frame(
        &mut self,
        start_by: Option<Instant>,
        until: Instant,
    ) -> Result<(u16, Vec<u8>)> {
        let Some(limit) = start_by.filter(|t| *t < until) else {
            return self.next_before(until);
        };
        match self.next_before(limit) {
            // Keep the original absolute deadline for a large ledger frame
            // already in flight. Other overlay traffic never buys more time.
            Err(e) if e.is::<Timeout>() && self.frame.ledger_in_progress() => {
                self.next_before(until)
            }
            result => result,
        }
    }
    pub fn replied(&mut self, kind: u32, elapsed: Duration) {
        if self.work == Some(Work::Live)
            && let Some(window) = self.responses.get_mut(kind as usize)
        {
            if kind == 1
                && let Some(conn) = &self.connection
            {
                conn.0.acquisition.live_tx_replies.fetch_add(1, Relaxed);
            }
            self.peak_reply = self.peak_reply.max(Some(elapsed));
            window.observe(elapsed)
        }
    }
    pub fn take_peak_reply(&mut self) -> Option<Duration> {
        self.peak_reply.take()
    }
    // Estimate one base, transaction and state round on the same TLS
    // session. Connection, idle, pacing and commit time do not enter it.
    pub fn live_cost_ms(&self) -> Option<u64> {
        self.responses.iter().map(ResponseWindow::median_ms).sum()
    }
    pub fn request_result(&self, ok: bool) {
        if let (Some(work), Some(conn)) = (self.work, &self.connection) {
            conn.0.acquisition.get(work).request(ok);
        }
    }
    pub fn monitor(&mut self, traffic: Arc<Traffic>) {
        self.stats.traffic = Some(traffic.clone());
        self.connection = Some(Connection::new(traffic));
    }
    // Preserve the TLS stream across bounded observation windows.
    pub fn renew(&mut self) {
        self.deadline = Instant::now() + Duration::from_secs(60);
        self.stream.get_mut().1 = self.deadline;
        self.reset_window();
    }
    fn reset_window(&mut self) {
        self.window = Instant::now() + Duration::from_secs(60);
        self.stats.reset_window(self.work == Some(Work::Live));
        self.left = 96 * 1024 * 1024;
    }
    pub fn request_due(&self) -> Instant {
        self.next_request
    }
    pub fn begin_early(&mut self) {
        self.deep_live = false;
        self.limit_silence = false;
        self.deadline = Instant::now() + Duration::from_millis(750);
        self.stream.get_mut().1 = self.deadline;
    }
    pub fn begin_live(&mut self) {
        self.work = Some(Work::Live);
        self.limit_silence = false;
        // Operation deadline is independent of the rolling transport budget.
        self.deadline = Instant::now() + Duration::from_secs(60);
        self.stream.get_mut().1 = self.deadline;
    }
    pub fn take_preclose(&mut self) -> Option<Preclose> {
        self.preclose
            .take()
            .filter(|_| self.work == Some(Work::Live))
    }
    // Drain the same live socket once before a scheduling decision. Never send
    // another request or let unrelated frames renew this deadline.
    pub fn await_announcement(&mut self, n: u32, hash: &[u8; 32], direct: bool) -> Result<()> {
        let now = Instant::now();
        let until = now + self.stats.announcement_budget(n, direct, now);
        for _ in 0..128 {
            if self.stats.announced(n, hash) || Instant::now() >= until {
                break;
            }
            match self.next_before(until) {
                Err(e) if e.is::<Timeout>() => break,
                Err(e) => return Err(e),
                Ok(_) => {}
            }
        }
        Ok(())
    }
    pub fn idle(&mut self, preclose: bool) -> Result<()> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        if self.work != Some(Work::Live) {
            return Ok(());
        }
        self.begin_live();
        let end = Instant::now() + Duration::from_millis(20);
        for _ in 0..32 {
            if Instant::now() >= end {
                break;
            }
            if self.stream.ssl().pending() == 0
                && poll(
                    &mut [PollFd::new(&self.stream.get_ref().0, PollFlags::IN)],
                    Some(&Timespec::default()),
                )? == 0
            {
                break;
            }
            match self.next_before(end) {
                Err(e) if e.is::<Timeout>() => break,
                Err(e) => return Err(e),
                Ok((30, frame)) if preclose => {
                    if let Some(conn) = &self.connection {
                        let at = Instant::now();
                        if self.preclose.as_ref().is_none_or(|pool| pool.expired(at)) {
                            self.preclose = Some(Preclose::new(at, conn.0.clone()));
                        }
                        if let Some(pool) = &mut self.preclose {
                            pool.observe(&frame);
                        }
                    }
                }
                Ok(_) => {}
            }
        }
        Ok(())
    }
    pub fn send(&mut self, t: u16, data: &[u8]) -> Result<()> {
        if matches!(t, 31 | 42) {
            if self.work.is_some_and(Work::historical) {
                static NEXT: std::sync::Mutex<Option<Instant>> = std::sync::Mutex::new(None);
                let mut next = NEXT.lock().map_err(|_| "history budget")?;
                pace_request(
                    &mut self.next_request,
                    Some(&mut next),
                    Instant::now,
                    std::thread::sleep,
                );
            } else {
                let start = Instant::now();
                pace_request(
                    &mut self.next_request,
                    None,
                    Instant::now,
                    std::thread::sleep,
                );
                if self.work == Some(Work::Live)
                    && let Some(conn) = &self.connection
                {
                    conn.0
                        .acquisition
                        .pacing_us
                        .fetch_add(start.elapsed().as_micros() as u64, Relaxed);
                }
            }
        }
        let mut buf = Vec::new();
        buf.extend_from_slice(&u32::try_from(data.len())?.to_be_bytes());
        buf.extend_from_slice(&t.to_be_bytes());
        buf.extend_from_slice(data);
        transport(self.stream.write_all(&buf).map_err(Into::into))?;
        if let Some(conn) = &self.connection {
            conn.0.sent.fetch_add(buf.len() as u64, Relaxed);
            if matches!(t, 31 | 42) {
                if self.work == Some(Work::History) {
                    conn.0.acquisition.peer_starts.fetch_add(1, Relaxed);
                }
                conn.0.requests.fetch_add(1, Relaxed);
            }
        }
        Ok(())
    }
    pub fn next(&mut self) -> Result<(u16, Vec<u8>)> {
        self.next_before(self.deadline)
    }
    pub fn next_before(&mut self, until: Instant) -> Result<(u16, Vec<u8>)> {
        let deadline = until.min(self.deadline);
        if Instant::now() >= deadline {
            return Err(Timeout.into());
        }
        self.stream.get_mut().1 = deadline;
        let result = self.receive();
        self.stream.get_mut().1 = self.deadline;
        result
    }
    fn receive(&mut self) -> Result<(u16, Vec<u8>)> {
        let (t, b) = self.read_frame()?;
        self.dispatch(t, b)
    }

    fn groupable(t: u16, frame: &[u8]) -> bool {
        t == 41
            && frame.len() <= Validation::MAX_BYTES + 8
            && Fields::parse(frame, &[], &[1], 0).is_ok_and(|f| f.has(1))
    }

    // Observer only. Inspect already readable bytes, with one fixed deadline
    // across the burst. Do not cross a non-validation frame or a window.
    pub fn observe(&mut self) -> Result<()> {
        use rustix::event::{PollFd, PollFlags, Timespec, poll};
        let (t, b) = self.read_frame()?;
        if !Self::groupable(t, &b) {
            return self.dispatch(t, b).map(|_| ());
        }
        let mut group = vec![b];
        let until = self.deadline.min(Instant::now() + Duration::from_millis(2));
        self.stream.get_mut().1 = until;
        let extra: Result<_> = (|| {
            while group.len() < 8 && self.stats.frames < 16384 && Instant::now() < until {
                if self.stream.ssl().pending() == 0
                    && poll(
                        &mut [PollFd::new(&self.stream.get_ref().0, PollFlags::IN)],
                        Some(&Timespec::default()),
                    )? == 0
                {
                    break;
                }
                match self.read_frame() {
                    Ok((41, next)) if Self::groupable(41, &next) => group.push(next),
                    Ok(other) => return Ok(Some(other)),
                    Err(e) if e.is::<Timeout>() => break,
                    Err(e) => return Err(e),
                }
            }
            Ok(None)
        })();
        self.stream.get_mut().1 = self.deadline;
        self.stats
            .validations(group.iter().map(Vec::as_slice), now)?;
        if let Some((t, b)) = extra? {
            self.dispatch(t, b)?;
        }
        Ok(())
    }

    fn read_frame(&mut self) -> Result<(u16, Vec<u8>)> {
        if self.work == Some(Work::Live) && Instant::now() >= self.window {
            self.reset_window();
        }
        require(
            self.stats.frames < 16384 && Instant::now() < self.deadline,
            "session limit",
        )?;
        let (t, b) = transport(self.frame.read(&mut self.stream, &mut self.left))?;
        if let Some(conn) = &self.connection {
            if self.work == Some(Work::History) && matches!(t, 32 | 42) {
                conn.0
                    .acquisition
                    .peer_bytes
                    .fetch_add((b.len() + 6) as u64, Relaxed);
            }
            conn.0.received.fetch_add((b.len() + 6) as u64, Relaxed);
        }
        self.stats.frames += 1;
        if t != 34
            && let Some(live) = &self.stats.live
            && (t == 15 || self.stats.frames % 64 == 1)
        {
            let source = self.stream.get_ref().0.peer_addr()?;
            let mut c = live.lock().map_err(|_| "peer book")?;
            c.peers.seen(source);
            if t == 15 {
                c.peers.advertise(source, &b)?;
            }
        }
        Ok((t, b))
    }
    fn dispatch(&mut self, t: u16, b: Vec<u8>) -> Result<(u16, Vec<u8>)> {
        if t == 34 {
            self.stats
                .status(&b, self.stream.get_ref().0.peer_addr()?)?;
            return Ok((t, b));
        }
        if let Some(reply) = self.stats.handle(t, &b, now)? {
            self.send(t, &reply)?
        }
        Ok((t, b))
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_rollover_preserves_hint_time_and_resets_accounting() {
        let at = Instant::now();
        let mut stats = Stats {
            frames: 9000,
            accepted: Some((41, [7; 32], at)),
            status_seq: Some((41, at)),
            ..Stats::default()
        };
        stats.reset_window(true);
        assert_eq!(stats.frames, 0);
        assert_eq!(stats.accepted, Some((41, [7; 32], at)));
        assert_eq!(
            stats.announcement_budget(42, true, at + Duration::from_secs(6)),
            Duration::from_millis(300)
        );
        stats.reset_window(false);
        assert!(stats.accepted.is_none() && stats.status_seq.is_none());
    }
    #[test]
    fn only_recent_parent_status_extends_the_first_direct_wait() {
        let mut stats = Stats::default();
        let at = Instant::now();
        let short = Duration::from_millis(90);
        assert_eq!(stats.announcement_budget(42, true, at), short);
        stats.status_seq = Some((41, at));
        assert_eq!(
            stats.announcement_budget(42, true, at),
            Duration::from_millis(300)
        );
        assert_eq!(stats.announcement_budget(42, false, at), short);
        for n in [41, 43] {
            assert_eq!(stats.announcement_budget(n, true, at), short);
        }
        assert_eq!(
            stats.announcement_budget(42, true, at + Duration::from_secs(8)),
            short
        );
        stats.status_seq = Some((u32::MAX, at));
        assert_eq!(stats.announcement_budget(0, true, at), short);
    }
    #[test]
    fn only_matching_accepted_status_signals_readiness() {
        let mut stats = Stats::default();
        let addr = "1.1.1.1:1".parse().unwrap();
        for event in [2, 3, 1, 4] {
            let mut frame = vec![16, event, 24, 42];
            bytes(&mut frame, 4, &[7; 32]);
            stats.status(&frame, addr).unwrap();
            assert_eq!(stats.announced(42, &[7; 32]), matches!(event, 2 | 3));
            assert!(!stats.announced(41, &[7; 32]));
            assert!(!stats.announced(42, &[8; 32]));
        }
    }
    #[test]
    fn observer_burst_stops_at_other_frames_and_bad_envelopes() {
        let wire = [10, 1, 0];
        assert!(Session::groupable(41, &wire));
        assert!(!Session::groupable(2, &wire));
        assert!(!Session::groupable(34, &wire));
        assert!(!Session::groupable(41, &wire[..2]));
        assert!(!Session::groupable(41, &[10, 1, 0, 10, 1, 1]));
        assert!(!Session::groupable(41, &vec![0; Validation::MAX_BYTES + 9]));
    }
    #[test]
    fn session_lifetime() {
        let traffic = Arc::new(Traffic::default());
        let first = Connection::new(traffic.clone());
        let second = Connection::new(traffic.clone());
        assert_eq!(traffic.sessions.load(Relaxed), 2);
        drop(first);
        assert_eq!(traffic.sessions.load(Relaxed), 1);
        drop(second);
        assert_eq!(traffic.sessions.load(Relaxed), 0);
    }
    #[test]
    fn framing() {
        let mut left = 12;
        assert_eq!(
            Frame::default()
                .read(&mut &[0, 0, 0, 2, 0, 3, 8, 0][..], &mut left)
                .unwrap(),
            (3, vec![8, 0])
        );
        for data in [[0, 0, 0, 1, 0, 3], [128, 0, 0, 1, 0, 3], [0; 6]] {
            assert!(Frame::default().read(&mut &data[..], &mut left).is_err())
        }
    }
    #[test]
    fn only_an_incomplete_ledger_frame_keeps_the_transfer_deadline() {
        for kind in [3, 32, 34, 41] {
            let mut frame = Frame::default();
            let mut left = 8;
            assert!(frame.read(&mut &[0, 0, 0, 2, 0][..], &mut left).is_err());
            assert!(!frame.ledger_in_progress());
            assert!(frame.read(&mut &[kind, 8][..], &mut left).is_err());
            assert_eq!(frame.ledger_in_progress(), kind == 32);
            assert_eq!(
                frame.read(&mut &[0][..], &mut left).unwrap(),
                (u16::from(kind), vec![8, 0])
            );
            assert!(!frame.ledger_in_progress());
            assert_eq!(left, 0);
        }
    }
    #[test]
    fn fragmented_idle_read() {
        let mut frame = Frame::default();
        let mut left = 8;
        for chunk in [&[0, 0, 0][..], &[2, 0, 3, 8][..]] {
            assert!(frame.read(&mut &chunk[..], &mut left).is_err());
        }
        assert_eq!(
            frame.read(&mut &[0][..], &mut left).unwrap(),
            (3, vec![8, 0])
        );
        assert_eq!(left, 0);
    }
    #[test]
    fn separate_status_and_validation_observations() {
        use xrplite::evidence::{History, SignedList};
        let f = support::fixture();
        let pin = f["publisher"].as_str().unwrap().parse().unwrap();
        let mut history = History::new(&[pin], 800, 1300).unwrap();
        let mut c = live::Collector::new(
            history.clone(),
            1,
            1,
            log::Log {
                level: log::Level::Warn,
            },
        );
        let mut session = Stats {
            slot: c.hints.new_slot(),
            traffic: Some(c.traffic.clone()),
            ..Default::default()
        };
        let live = Arc::new(std::sync::Mutex::new(c));
        session.live = Some(live.clone());
        let addr = "1.1.1.1:1".parse().unwrap();
        let mut status = Vec::new();
        number(&mut status, 3, 583_130);
        session.status(&status, addr).unwrap();
        let mut invalid = status.clone();
        bytes(&mut invalid, 4, &[0; 31]);
        assert!(session.status(&invalid, addr).is_err());
        assert!(
            live.lock()
                .unwrap()
                .hints
                .recent(Instant::now())
                .next()
                .is_none()
        );
        bytes(&mut status, 4, &[0; 32]);
        number(&mut status, 7, 100);
        number(&mut status, 8, 200);
        session.status(&status, addr).unwrap();
        let mut frame = Vec::new();
        bytes(&mut frame, 1, &support::bytes(&f["headers"][0]["vote"]));
        session.handle(41, &frame, || Ok(1200)).unwrap();
        let mut invalid = frame.clone();
        invalid[8] ^= 1;
        session.handle(41, &invalid, || Ok(992)).unwrap();
        assert_eq!(
            live.lock().unwrap().hints.below_fingerprint_counts(),
            (1, 0, 0)
        );
        session.handle(41, &frame, || Ok(992)).unwrap();
        {
            let mut c = live.lock().unwrap();
            let samples: Vec<_> = c.hints.recent(Instant::now()).collect();
            assert_eq!(samples.len(), 2);
            assert_eq!(samples[0].0, "below_fingerprint_status");
            assert_eq!(samples[0].1.seq, 583_130);
            assert_eq!(samples[0].1.signer_resolved, None);
            assert_eq!(samples[1].0, "below_fingerprint_validation");
            assert_eq!(samples[1].1.seq, 42);
            assert_eq!(samples[1].1.signer_resolved, Some(false));
            assert_eq!(c.hints.latest(Instant::now()), None);
            assert_eq!(c.last_event, 0);
            history
                .apply(
                    &SignedList::verify(&serde_json::to_vec(&f["listing"]).unwrap(), pin).unwrap()
                        [0],
                    900,
                )
                .unwrap();
            c.history = history;
        }
        assert!(
            session
                .validations([frame.as_slice(), &invalid, &[255]], || Ok(992))
                .is_err()
        );
        assert_eq!(session.rejected_validations, 2);
        let c = live.lock().unwrap();
        assert_eq!(c.hints.below_fingerprint_counts(), (1, 2, 1));
        assert_eq!(
            c.hints
                .recent(Instant::now())
                .last()
                .unwrap()
                .1
                .signer_resolved,
            Some(true)
        );
        assert_eq!(c.last_event, 992);
        assert!(!c.blocked);
        let summary = session.to_string();
        assert!(summary.contains("session slot 1"));
        assert!(summary.contains("peer status ledger 583130"));
        assert!(summary.contains("relayed validation ledger 42"));
        assert!(!summary.contains(&addr.to_string()));
    }

    #[test]
    fn observations() {
        let mut s = Stats::default();
        assert_eq!(
            s.handle(3, &[8, 0, 16, 128, 1], now).unwrap().unwrap(),
            [8, 1, 16, 128, 1]
        );
        for bad in [&[8, 1, 8, 0][..], &[8, 128, 0], &[16, 0], &[8, 2]] {
            assert!(s.handle(3, bad, now).is_err())
        }
        let mut b = Vec::new();
        bytes(
            &mut b,
            1,
            include_bytes!("../../../tests/fixtures/109037289.val"),
        );
        s.handle(41, &b, now).unwrap();
        b[8] ^= 1;
        s.handle(41, &b, now).unwrap();
        assert_eq!(
            (s.validations, s.rejected_validations, s.rejected_manifests),
            (1, 1, 0)
        );
    }
}

#[test]
fn shared_history_budget_includes_joins_and_never_bursts() {
    use std::cell::Cell;
    let start = Instant::now();
    let at = Cell::new(start);
    let mut shared = None;
    let mut lanes = [start; 3];
    for (i, work, expected) in [
        (0, Work::History, 0),
        (1, Work::Join, 85),
        (1, Work::History, 210),
        (2, Work::Live, 210),
        (2, Work::Repair, 335),
        (0, Work::History, 335),
    ] {
        pace_request(
            &mut lanes[i],
            work.historical().then_some(&mut shared),
            || at.get(),
            |wait| at.set(at.get() + wait),
        );
        assert_eq!(at.get() - start, Duration::from_millis(expected));
    }
    at.set(start + Duration::from_secs(20));
    for lane in &mut lanes {
        pace_request(
            lane,
            Some(&mut shared),
            || at.get(),
            |wait| at.set(at.get() + wait),
        );
    }
    assert_eq!(at.get() - start, Duration::from_millis(20170));
}
