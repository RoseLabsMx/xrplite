//! Locally selected labels and aggregate counters only. Never print URLs, keys,
//! HTTP bodies, RPC error text or transport errors.
use super::*;
use log::{Level::*, Log};

pub(super) struct Diagnostics {
    log: Log,
    last_limits: (u64, usize),
    mode: &'static str,
    pub(super) stage: &'static str,
    pub(super) status: Option<u16>,
    pub(super) target: Option<u32>,
    pub(super) reason: Option<&'static str>,
    pub(super) last_issue: Option<&'static str>,
    since: Instant,
    totals: (u64, u64, u64),
    requests: u64,
    latency: Duration,
    decode: Duration,
}

impl Diagnostics {
    pub(super) fn new(log: Log, archive: bool) -> Self {
        let mode = if archive { "archive" } else { "rpc" };
        log.event(
            Info,
            "XRPLA",
            format_args!("{mode} enabled for optional history with automatic pacing"),
        );
        Self {
            log,
            last_limits: (1 << 20, 1),
            mode,
            stage: mode,
            status: None,
            target: None,
            reason: None,
            last_issue: None,
            since: Instant::now(),
            totals: (0, 0, 0),
            requests: 0,
            latency: Duration::ZERO,
            decode: Duration::ZERO,
        }
    }
    pub(super) fn catalog(&self, generation: u64, first: u32, last: u32) {
        self.log.event(
            Info,
            "XRPLA",
            format_args!(
                "Verified catalog generation {generation}, advertised ledgers {first}–{last}"
            ),
        );
    }
    pub(super) fn transfer(&mut self, n: u32, bytes: usize, elapsed: Duration) {
        self.requests += 1;
        self.latency += elapsed;
        self.log.event(
            Debug,
            "XRPLA",
            format_args!(
                "{} for ledger {n}, {bytes} bytes in {} ms",
                self.stage,
                elapsed.as_millis()
            ),
        );
    }
    pub(super) fn decoded(&mut self, elapsed: Duration) {
        self.decode += elapsed;
    }
    pub(super) fn issue(&mut self, n: u32, reason: &'static str, b: &Budget) {
        let level = if self.last_issue == Some(reason) && !b.disabled {
            Debug
        } else {
            Warn
        };
        self.last_issue = Some(reason);
        let code = self
            .status
            .take()
            .map_or(String::new(), |code| format!(" HTTP {code}"));
        let action = if reason == "outside archive coverage" {
            "waiting for catalog refresh or a covered target".to_owned()
        } else if b.disabled {
            "disabled until restart".to_owned()
        } else {
            format!(
                "next eligible in {} ms",
                b.next.saturating_duration_since(Instant::now()).as_millis()
            )
        };
        self.log.event(
            level,
            "XRPLA",
            format_args!(
                "{} for ledger {n}{code}, {reason}, {action}. Ordinary history fallback available",
                self.stage
            ),
        );
    }
    pub(super) fn recovered(&mut self, n: u32) {
        if self.last_issue.take().is_some() {
            self.log.event(
                Info,
                "XRPLA",
                format_args!("{} supplied verified data for ledger {n}", self.mode),
            );
        }
    }
    pub(super) fn report(&mut self, stats: &Acquisition, b: &Budget) {
        let limits = (b.bytes, b.width());
        if limits != self.last_limits {
            self.log.event(
                Info,
                "XRPLA",
                format_args!(
                    "Automatic pacing changed to {} KiB/s, {} ms spacing, {} request slots",
                    b.bytes / 1024,
                    b.interval.as_millis(),
                    b.width()
                ),
            );
            self.last_limits = limits;
        }
        let elapsed = self.since.elapsed();
        if elapsed < Duration::from_secs(30) {
            return;
        }
        let current = if self.mode == "archive" {
            (
                &stats.archive_starts,
                &stats.archive_bytes,
                &stats.archive_commits,
            )
        } else {
            (&stats.rpc_starts, &stats.rpc_bytes, &stats.rpc_commits)
        };
        let totals = (
            current.0.load(Relaxed),
            current.1.load(Relaxed),
            current.2.load(Relaxed),
        );
        let starts = totals.0.saturating_sub(self.totals.0);
        let bytes = totals.1.saturating_sub(self.totals.1);
        let ledgers = totals.2.saturating_sub(self.totals.2);
        let secs = elapsed.as_secs_f64();
        let latency = self
            .latency
            .as_millis()
            .checked_div(self.requests as u128)
            .map_or("n/a".to_string(), |ms| format!("{ms} ms"));
        let cost = totals
            .1
            .checked_div(totals.2)
            .map_or("n/a".to_string(), |v| v.to_string());
        let state = if b.disabled {
            "disabled"
        } else if let Some(reason) = stats.paused() {
            reason
        } else if b.failures > 0 {
            "backoff"
        } else if starts == 0 && ledgers == 0 {
            "idle"
        } else {
            self.stage
        };
        let wait = b.next.saturating_duration_since(Instant::now()).as_millis();
        self.log.event(Info,"XRPLA",format_args!(
            "{} {state}, {starts} starts, {:.1} KiB/s, mean response {latency}, {} ms decode, {ledgers} committed ({:.2}/s), {cost} bytes/commit since start. Pacing {} KiB/s, {} ms spacing, {} slots, {wait} ms to next eligible start",
            self.mode, bytes as f64/1024./secs, self.decode.as_millis(),
            ledgers as f64/secs, b.bytes/1024, b.interval.as_millis(), b.width()
        ));
        self.totals = totals;
        self.since = Instant::now();
        self.requests = 0;
        self.latency = Duration::ZERO;
        self.decode = Duration::ZERO;
    }
}
