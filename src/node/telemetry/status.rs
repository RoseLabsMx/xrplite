//! Diagnostic samples only. No network calls or process sampling under locks.
use crate::*;
use log::{Level::Info, Log};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

fn process() -> Option<String> {
    let output = std::process::Command::new("/bin/ps")
        .env("LC_ALL", "C")
        .args([
            "-p",
            &std::process::id().to_string(),
            "-o",
            "rss=",
            "-o",
            "pcpu=",
        ])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let mut fields = std::str::from_utf8(&output.stdout).ok()?.split_whitespace();
    let kib = fields.next()?.parse::<u64>().ok()?;
    let cpu = fields.next()?.parse::<f64>().ok()?;
    Some(format!(
        "{:.1} MiB resident, {cpu:.1}% CPU",
        kib as f64 / 1024.
    ))
}
fn progress(count: u32, secs: u32, target: u32, days: u32) -> f64 {
    (count as f64 / target as f64)
        .min(secs as f64 / (days as f64 * 86400.))
        .min(1.)
        * 100.
}
fn sample(s: &worker::Shared, prev: &mut (Instant, u64)) -> Result<[String; 3]> {
    let state = worker::lock(s)?;
    let st = state.native.as_ref().ok_or("store")?;
    let at = now()?;
    let c = state
        .authority
        .as_ref()
        .ok_or("authority")?
        .lock()
        .map_err(|_| "collector")?;
    let status = if c.blocked || st.failed {
        "halted"
    } else if !st.repair.is_empty() {
        "repairing storage"
    } else if c.peers.diversity() < 2 {
        "waiting for more peer networks"
    } else if !c.healthy(at) {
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
        "{status} with {} sessions, {} recent peers across {} subnets, {} peer failures since startup. Last list refresh {}",
        c.traffic.sessions.load(Ordering::Relaxed),
        c.peers.recent(),
        c.peers.diversity(),
        c.peers.failures,
        c.last_refresh.map_or("pending".into(), |t| format!(
            "{}s ago",
            at.saturating_sub(t)
        ))
    );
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
    let usage = process().unwrap_or_else(|| "Process sample unavailable".into());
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
pub fn watch(s: worker::Shared, stop: Arc<AtomicBool>, log: Log, seconds: u64) {
    if log.level < Info {
        return;
    }
    let mut prev = (Instant::now(), 0);
    while !stop.load(Ordering::Relaxed) {
        for _ in 0..seconds * 5 {
            if stop.load(Ordering::Relaxed) {
                return;
            }
            std::thread::sleep(Duration::from_millis(200));
        }
        match sample(&s, &mut prev) {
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
