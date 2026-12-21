//! Fixed dimensions only. These process-local counters never supply evidence.
use crate::*;
use std::{
    fmt::Write,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Work {
    History,
    Join,
    Live,
    Repair,
}
impl Work {
    pub fn name(self) -> &'static str {
        match self {
            Self::History => "history",
            Self::Join => "join",
            Self::Live => "live",
            Self::Repair => "repair",
        }
    }
    pub fn historical(self) -> bool {
        matches!(self, Self::History | Self::Join)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Failure {
    Timeout,
    Cooldown,
    Hash,
    Transactions,
    Io,
    Busy,
    Handshake,
    Reply,
    Other,
}
impl Failure {
    const ALL: [Self; 9] = [
        Self::Timeout,
        Self::Cooldown,
        Self::Hash,
        Self::Transactions,
        Self::Io,
        Self::Busy,
        Self::Handshake,
        Self::Reply,
        Self::Other,
    ];
    pub fn classify(e: &(dyn std::error::Error + 'static)) -> Self {
        if e.is::<wire::Timeout>() {
            Self::Timeout
        } else if e.is::<xrplite::HashMismatch>() {
            Self::Hash
        } else if e.is::<xrplite::TransactionError>() {
            Self::Transactions
        } else if e.is::<io::Error>() {
            Self::Io
        } else {
            match e.to_string().as_str() {
                "peer cooldown" => Self::Cooldown,
                "upgrade rejected HTTP 503" | "upgrade rejected HTTP 429" => Self::Busy,
                "peer TLS handshake" | "upgrade limit" => Self::Handshake,
                "unexpected ledger reply" | "missing or wrong ledger" => Self::Reply,
                _ => Self::Other,
            }
        }
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Timeout => "timeout",
            Self::Cooldown => "cooldown",
            Self::Hash => "hash",
            Self::Transactions => "transactions",
            Self::Io => "io",
            Self::Busy => "busy",
            Self::Handshake => "handshake",
            Self::Reply => "reply",
            Self::Other => "other",
        }
    }
}

#[derive(Default)]
pub struct Counts {
    pub committed: AtomicU64,
    pub attempts: AtomicU64,
    pub active: AtomicU64,
    pub delay_ms: AtomicU64,
    pub backoff_ms: AtomicU64,
    pub priority_ms: AtomicU64,
    batches: AtomicU64,
    failed: AtomicU64,
    latency_ms: AtomicU64,
    peer_ok: AtomicU64,
    peer_failed: AtomicU64,
    failures: [AtomicU64; Failure::ALL.len()],
}
impl Counts {
    pub fn request(&self, success: bool) {
        let n = if success {
            &self.peer_ok
        } else {
            &self.peer_failed
        };
        n.fetch_add(1, Relaxed);
    }
    pub fn failure(&self, reason: Failure) {
        self.failures[reason as usize].fetch_add(1, Relaxed);
    }
    pub fn attempt<T>(&self, fetch: impl FnOnce() -> Result<T>) -> Result<T> {
        self.attempts.fetch_add(1, Relaxed);
        self.active.fetch_add(1, Relaxed);
        let result = fetch();
        self.active.fetch_sub(1, Relaxed);
        if let Err(e) = &result {
            self.failure(Failure::classify(e.as_ref()));
        }
        result
    }
    pub fn finish(&self, elapsed: Duration, failed: bool) {
        self.latency_ms
            .fetch_add(elapsed.as_millis() as u64, Relaxed);
        self.batches.fetch_add(1, Relaxed);
        self.failed.fetch_add(u64::from(failed), Relaxed);
    }
    pub fn summary(&self) -> String {
        format!(
            "{} attempts, {} failed batches, {} active, {} ms retry, {} ms backoff, {} ms live wait",
            self.attempts.load(Relaxed),
            self.failed.load(Relaxed),
            self.active.load(Relaxed),
            self.delay_ms.load(Relaxed),
            self.backoff_ms.load(Relaxed),
            self.priority_ms.load(Relaxed)
        )
    }
}

#[derive(Default)]
pub struct Acquisition {
    // Scheduling hint for optional history only. Never supplies trust or
    // delays mandatory joins and repairs.
    pub history_pause: std::sync::Mutex<Option<&'static str>>,
    pub staged_peak: AtomicU64,
    pub peer_starts: AtomicU64,
    pub peer_bytes: AtomicU64,
    pub useful_bytes: AtomicU64,
    pub pack_starts: AtomicU64,
    pub pack_bytes: AtomicU64,
    pub state_bytes: AtomicU64,
    pub discarded_bytes: AtomicU64,
    pub pack_commits: AtomicU64,
    pub mixed_commits: AtomicU64,
    pub rpc_starts: AtomicU64,
    pub rpc_bytes: AtomicU64,
    pub rpc_commits: AtomicU64,
    // ETA only. A snapshot is valid for one optional target.
    archive_work: std::sync::Mutex<Option<(Instant, u32, f64)>>,
    pub archive_starts: AtomicU64,
    pub archive_bytes: AtomicU64,
    pub archive_commits: AtomicU64,
    pub source_failures: AtomicU64,
    pub no_coverage_ms: AtomicU64,
    pub supplements: AtomicU64,
    work: [Counts; 4],
    pub discovered: AtomicU64,
    pub delegated: AtomicU64,
    pub cached: AtomicU64,
    pub direct_waits: AtomicU64,
    pub direct_announcements: AtomicU64,
    pub announcement_waits: AtomicU64,
    pub idle_proof_rounds: AtomicU64,
    pub idle_proof_ready: AtomicU64,
    pub idle_proof_failures: AtomicU64,
    pub live_tx_replies: AtomicU64,
    pub probes: AtomicU64,
    pub probe_ms: AtomicU64,
    pub pacing_us: AtomicU64,
    pub vote_write_us: AtomicU64,
    pub vote_groups: AtomicU64,
    pub vote_writes: AtomicU64,
    stalled: std::sync::Mutex<Option<Instant>>,
    recoveries: AtomicU64,
    over_15s: AtomicU64,
    over_60s: AtomicU64,
}
impl Acquisition {
    pub fn archive_work(&self, target: u32, credit: f64) {
        if let Ok(mut work) = self.archive_work.lock() {
            *work = (credit > 0.).then(|| (Instant::now(), target, credit));
        }
    }
    pub fn pending_work(&self, target: u32, now: Instant) -> f64 {
        self.archive_work
            .lock()
            .ok()
            .and_then(|v| *v)
            .filter(|&(at, n, _)| {
                n == target && now.saturating_duration_since(at) < Duration::from_secs(15)
            })
            .map_or(0., |(_, _, credit)| credit)
    }

    pub fn paused(&self) -> Option<&'static str> {
        self.history_pause
            .lock()
            .map(|v| *v)
            .unwrap_or(Some("resource sample unavailable"))
    }
    // Count complete failure episodes even when they fall between scrapes.
    pub fn history_progress(&self, committed: bool, at: Instant) {
        let Ok(mut stalled) = self.stalled.lock() else {
            return;
        };
        if !committed {
            stalled.get_or_insert(at);
        } else if let Some(start) = stalled.take() {
            let seconds = at.saturating_duration_since(start).as_secs();
            self.recoveries.fetch_add(1, Relaxed);
            if seconds >= 15 {
                self.over_15s.fetch_add(1, Relaxed);
            }
            if seconds >= 60 {
                self.over_60s.fetch_add(1, Relaxed);
            }
        }
    }
    pub fn get(&self, work: Work) -> &Counts {
        &self.work[work as usize]
    }
    pub fn render(&self, out: &mut String) -> std::fmt::Result {
        for (name, value) in [
            ("history_peer_starts", &self.peer_starts),
            ("history_peer_bytes", &self.peer_bytes),
            ("history_useful_bytes", &self.useful_bytes),
            ("history_pack_starts", &self.pack_starts),
            ("history_pack_bytes", &self.pack_bytes),
            ("history_state_bytes", &self.state_bytes),
            ("history_discarded_bytes", &self.discarded_bytes),
            ("history_pack_commits", &self.pack_commits),
            ("history_mixed_commits", &self.mixed_commits),
            ("history_rpc_starts", &self.rpc_starts),
            ("history_rpc_bytes", &self.rpc_bytes),
            ("history_rpc_commits", &self.rpc_commits),
            ("history_archive_starts", &self.archive_starts),
            ("history_archive_bytes", &self.archive_bytes),
            ("history_archive_commits", &self.archive_commits),
            ("history_source_failures", &self.source_failures),
            ("history_no_coverage_ms", &self.no_coverage_ms),
            ("history_supplements", &self.supplements),
            ("history_discovered", &self.discovered),
            ("history_delegated", &self.delegated),
            ("direct_waits", &self.direct_waits),
            ("direct_announcements", &self.direct_announcements),
            ("announcement_waits", &self.announcement_waits),
            ("idle_proof_rounds", &self.idle_proof_rounds),
            ("idle_proof_ready", &self.idle_proof_ready),
            ("idle_proof_failures", &self.idle_proof_failures),
            ("live_tx_replies", &self.live_tx_replies),
            ("live_probes", &self.probes),
            ("live_probe_ms", &self.probe_ms),
            ("live_pacing_us", &self.pacing_us),
            ("vote_write_us", &self.vote_write_us),
            ("vote_groups", &self.vote_groups),
            ("vote_writes", &self.vote_writes),
        ] {
            writeln!(out, "xrplite_{name}_total {}", value.load(Relaxed))?;
        }
        writeln!(
            out,
            "xrplite_history_staged_peak_bytes {}",
            self.staged_peak.load(Relaxed)
        )?;
        for work in [Work::History, Work::Join, Work::Live, Work::Repair] {
            let c = self.get(work);
            let key = work.name();
            for (suffix, n) in [
                ("committed_total", &c.committed),
                ("attempts_total", &c.attempts),
                ("active", &c.active),
                ("retry_ms", &c.delay_ms),
                ("backoff_ms_total", &c.backoff_ms),
                ("batches_total", &c.batches),
                ("failed_batches_total", &c.failed),
                ("batch_ms_total", &c.latency_ms),
                ("peer_success_total", &c.peer_ok),
                ("peer_failure_total", &c.peer_failed),
            ] {
                writeln!(out, "xrplite_{key}_{suffix} {}", n.load(Relaxed))?;
            }
            for f in Failure::ALL {
                writeln!(
                    out,
                    "xrplite_{key}_errors_total{{reason=\"{}\"}} {}",
                    f.name(),
                    c.failures[f as usize].load(Relaxed)
                )?;
            }
        }
        writeln!(
            out,
            "xrplite_history_recoveries_total {}",
            self.recoveries.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_history_recoveries_ge_15s_total {}",
            self.over_15s.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_history_recoveries_ge_60s_total {}",
            self.over_60s.load(Relaxed)
        )?;
        if let Ok(stalled) = self.stalled.lock() {
            writeln!(
                out,
                "xrplite_history_stalled_ms {}",
                stalled.map_or(0, |s| s.elapsed().as_millis())
            )?;
        }
        writeln!(
            out,
            "xrplite_history_live_wait_ms_total {}",
            self.get(Work::History).priority_ms.load(Relaxed)
        )?;
        writeln!(
            out,
            "xrplite_history_reused_total {}",
            self.cached.load(Relaxed)
        )
    }
}

#[test]
fn recovery_counts_from_first_failure() {
    let stats = Acquisition::default();
    let t = Instant::now();
    for seconds in [14, 15, 60] {
        stats.history_progress(false, t);
        stats.history_progress(false, t + Duration::from_secs(10));
        stats.history_progress(true, t + Duration::from_secs(seconds));
    }
    assert_eq!(stats.recoveries.load(Relaxed), 3);
    assert_eq!(stats.over_15s.load(Relaxed), 2);
    assert_eq!(stats.over_60s.load(Relaxed), 1);
}

#[test]
fn acquisition_failure_labels() {
    for (message, reason) in [
        ("upgrade rejected HTTP 503", Failure::Busy),
        ("upgrade rejected HTTP 429", Failure::Busy),
        ("peer TLS handshake", Failure::Handshake),
        ("unexpected ledger reply", Failure::Reply),
        ("missing or wrong ledger", Failure::Reply),
        ("unrecognized remote input", Failure::Other),
    ] {
        let err: Box<dyn std::error::Error> = message.into();
        assert_eq!(Failure::classify(err.as_ref()), reason);
    }
}

#[test]
fn archive_estimate_expires_and_requires_current_target() {
    let a = Acquisition::default();
    a.archive_work(8, 3.);
    let t = Instant::now();
    assert_eq!(a.pending_work(8, t), 3.);
    assert_eq!(a.pending_work(7, t), 0.);
    assert_eq!(a.pending_work(8, t + Duration::from_secs(15)), 0.);
    a.archive_work(8, 0.);
    assert_eq!(a.pending_work(8, t), 0.);
}
