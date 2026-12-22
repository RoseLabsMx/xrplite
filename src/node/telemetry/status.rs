//! Diagnostic samples only. No network calls or process sampling under locks.
mod completion;
use crate::*;
use log::{Level::Info, Log};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use super::{
    acquisition::Work,
    progress::{Point, Window},
    resources::{Sampler, Usage},
};
fn progress(count: u32, secs: u32, target: u32, days: u32) -> f64 {
    (count as f64 / target as f64)
        .min(secs as f64 / (days as f64 * 86400.))
        .min(1.)
        * 100.
}
fn sample(
    s: &worker::Shared,
    prev: &mut (Instant, u64),
    usage: &Usage,
    eta: Option<u64>,
) -> Result<[String; 3]> {
    let state = worker::lock(s)?;
    let st = state.native.as_ref().ok_or("store")?;
    let at = now()?;
    let c = state
        .authority
        .as_ref()
        .ok_or("authority")?
        .lock()
        .map_err(|_| "collector")?;
    let reason = c.list_wait_reason(at);
    let status = if c.blocked || st.failed {
        "halted"
    } else if !st.repair.is_empty() {
        "repairing storage"
    } else if c.peers.diversity() < 2 {
        "waiting for more peer networks"
    } else if reason.is_some() {
        "waiting for fresh validator lists"
    } else if st.pending.is_some() {
        "closing a gap"
    } else if st.through == 0 {
        "waiting for a verified ledger"
    } else if st.header(st.through)?.close_time() > at {
        "waiting for the local clock to reach the ledger close time"
    } else if at
        .checked_sub(st.header(st.through)?.close_time())
        .is_some_and(|t| t <= state.max_age)
    {
        "tracking"
    } else {
        "catching up"
    };
    let net = format!(
        "{status} with {} sessions, {} recent peers across {} subnets, {} peer failures since startup ({}). Slow route switches {}. Last list refresh {}",
        c.traffic.sessions.load(Ordering::Relaxed),
        c.peers.recent(),
        c.peers.diversity(),
        c.peers.failures,
        c.peers.failure_summary(),
        c.peers.slow_switches,
        c.last_refresh.map_or("pending".into(), |t| format!(
            "{}s ago",
            at.saturating_sub(t)
        ))
    );
    let net = match reason {
        Some(issue) => format!("{net}. List check {issue}"),
        None => net,
    };
    let stats = c.traffic.clone();
    drop(c);
    let tip = st.through;
    let rate = st.filled.saturating_sub(prev.1) as f64 / prev.0.elapsed().as_secs_f64().max(0.001);
    *prev = (Instant::now(), st.filled);
    let history = if let Ok(Some(range)) = st.coverage() {
        let first = *range.start();
        let time = st.header(tip)?.close_time();
        let age = i64::from(at) - i64::from(time);
        let confirmed = tip.saturating_sub(2);
        let count = confirmed.saturating_sub(first);
        let span = if count > 0 {
            st.header(confirmed)?
                .close_time()
                .saturating_sub(st.header(first)?.close_time())
        } else {
            0
        };
        let pct = progress(count, span, st.policy.count, st.policy.days);
        let remaining = st.pending.map_or(String::new(), |n| {
            format!(
                ". {} missing in gap",
                n.saturating_sub(tip).saturating_sub(1)
            )
        });
        format!(
            "Ledgers {first}–{tip}, tip age {age}s. History {pct:.2}% ({count}/{} ledgers, {:.2}/{} days), {rate:.2} fetched/s{remaining}",
            st.policy.count,
            span as f64 / 86400.,
            st.policy.days
        )
    } else {
        format!(
            "No publishable range. {} bodies awaiting repair",
            st.repair.len()
        )
    };
    let root = st.policy.root.clone();
    let pressure = st.pressure;
    drop(state);
    let disk = journal::space(&root)?;
    let usage = usage.summary();
    let summary = stats.acquisition.get(Work::History).summary();
    let eta = eta.map_or_else(|| "unknown".to_owned(), |s| format!("{s}s"));
    let history = format!("{history}. Optional history {summary}. ETA {eta}");
    Ok([
        net,
        history,
        format!(
            "{usage}, {:.2} GiB free{}",
            disk as f64 / 1073741824.,
            if pressure == chain::Pressure::Normal {
                String::new()
            } else {
                format!(". {}", pressure.explain())
            }
        ),
    ])
}
pub fn watch(s: worker::Shared, stop: Arc<AtomicBool>, log: Log, seconds: u64, provider: bool) {
    let Some((traffic, root, guard)) = worker::lock(&s).ok().and_then(|state| {
        Some((
            state.authority.as_ref()?.lock().ok()?.traffic.clone(),
            state.native.as_ref()?.policy.root.clone(),
            state.native.as_ref()?.policy.guard.clone(),
        ))
    }) else {
        return;
    };
    let mut transitions = super::runtime::Transitions::default();
    let mut storage = String::new();
    let mut scan = Instant::now();
    let mut completion = completion::Completion::default();
    let mut prev = (Instant::now(), 0);
    let mut window = Window::default();
    let mut sampler = Sampler::default();
    let mut report = Instant::now() + Duration::from_secs(seconds);
    let mut poll = Instant::now();
    let mut usage = Usage::default();
    let mut eta = None;
    while !stop.load(Ordering::Relaxed) {
        if Instant::now() >= poll {
            use std::fmt::Write;
            let mut out = String::new();
            let (point, warning) = worker::lock(&s)
                .ok()
                .and_then(|mut state| {
                    traffic.runtime.observe(rpc::ready(&mut state));
                    let st = state.native.as_ref()?;
                    Some((
                        Point::read(st, &traffic.acquisition),
                        transitions.sample(st, &mut out),
                    ))
                })
                .unwrap_or_default();
            if let Some(r) = warning {
                log.event(log::Level::Warn,"Protocol",format_args!(
                    "Review amendments immediately. {} unsupported majorities, incomplete fields {}. Check server_info amendment_watch and docs/amendments.md",
                    r.unreviewed,r.malformed
                ));
            }
            if Instant::now() >= scan {
                storage.clear();
                if let Some((journal, segments)) = completion::sizes(&root) {
                    let _ = writeln!(storage, "xrplite_journal_bytes {journal}");
                    let _ = writeln!(storage, "xrplite_segment_bytes {segments}");
                }
                if let Ok(m) = std::fs::symlink_metadata(guard.join("head"))
                    && m.is_file()
                {
                    let _ = writeln!(storage, "xrplite_guard_bytes {}", m.len());
                }
                scan = Instant::now() + Duration::from_secs(60);
            }
            out.push_str(&storage);
            if let Some(p) = point {
                let _ = writeln!(out, "xrplite_retention_count {}", p.count);
                let _ = writeln!(out, "xrplite_retention_span_seconds {}", p.span);
                let _ = writeln!(out, "xrplite_retention_complete {}", u8::from(p.complete()));
            }
            eta = window.update(point, &mut out);
            usage = sampler.sample();
            if log.level >= Info {
                completion.report(point, usage.rss, &root, log);
            }
            if provider {
                let pressure = usage.pressure().or_else(|| {
                    if traffic.latency.recent_stall(Instant::now()) {
                        return Some("recent live publication delay");
                    }
                    let state = worker::lock(&s).ok()?;
                    let chain = state.native.as_ref()?;
                    let tip = chain.header(chain.through).ok()?;
                    (now().ok()?.saturating_sub(tip.close_time()) > state.max_age.min(12))
                        .then_some("stale live tip")
                });
                let prior = traffic.acquisition.paused();
                if prior != pressure
                    && let Ok(mut reason) = traffic.acquisition.history_pause.lock()
                {
                    *reason = pressure;
                    drop(reason);
                    if let Some(reason) = pressure {
                        log.event(Info,"XRPLA",format_args!("Optional history paused for {reason}. Live work, joins and repairs remain available"));
                    } else {
                        log.event(
                            Info,
                            "XRPLA",
                            format_args!("Optional history can resume after pressure cleared"),
                        );
                    }
                }
            }
            usage.render(&mut out);
            if let Ok(mut periodic) = traffic.periodic.lock() {
                *periodic = out;
            }
            poll = Instant::now() + Duration::from_secs(5);
        }
        if Instant::now() < report || log.level < Info {
            std::thread::sleep(Duration::from_millis(200));
            continue;
        }
        report = Instant::now() + Duration::from_secs(seconds);
        match sample(&s, &mut prev, &usage, eta) {
            Ok(lines) => {
                for (topic, line) in ["Network", "Backfill", "Resources"].into_iter().zip(lines) {
                    log.event(Info, topic, format_args!("{line}"));
                }
            }
            Err(_) => log.event(
                log::Level::Warn,
                "Application",
                format_args!("Status sample unavailable"),
            ),
        }
    }
}
#[test]
fn both_floors_limit_progress() {
    assert_eq!(progress(1, 86400, 4, 1), 25.);
    assert_eq!(progress(10, 43200, 4, 1), 50.);
    assert_eq!(progress(10, 100000, 4, 1), 100.);
}
