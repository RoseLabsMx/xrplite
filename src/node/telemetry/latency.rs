//! A bounded sample of direct successors. No peer identifiers or network data.
use crate::*;
use std::{collections::VecDeque, fmt::Write, sync::Mutex};

const LIMIT: usize = 256;
#[derive(Clone, Copy)]
pub struct Publication {
    pub seq: u32,
    pub support: Option<Instant>,
    pub selection: Instant,
    pub network: [Duration; 4],
    pub locks: Duration,
    pub commit: Duration,
    pub prune: Duration,
    pub released: Instant,
}

#[derive(Default)]
pub struct Latency(Mutex<VecDeque<Publication>>);
impl Latency {
    pub fn recent_stall(&self, now: Instant) -> bool {
        self.0.lock().is_ok_and(|rows| {
            rows.iter()
                .rev()
                .take_while(|r| now.saturating_duration_since(r.released) < Duration::from_secs(10))
                .any(|r| {
                    r.support.is_some_and(|t| {
                        r.released.saturating_duration_since(t) > Duration::from_secs(2)
                    })
                })
        })
    }
    pub fn record(&self, sample: Publication) {
        if let Ok(mut rows) = self.0.lock() {
            if rows.len() == LIMIT {
                rows.pop_front();
            }
            rows.push_back(sample);
        }
    }

    pub fn render(&self, out: &mut String) -> std::fmt::Result {
        // Never hold the recorder lock while sorting, formatting or doing I/O.
        let Ok(rows) = self.0.lock().map(|r| r.clone()) else {
            return Ok(());
        };
        writeln!(out, "xrplite_direct_samples {}", rows.len())?;
        // Publish a single coherent phase breakdown per projection. Sequence
        // numbers are values, never unbounded Prometheus labels.
        for (name, sample) in [
            ("latest", rows.back()),
            (
                "slowest",
                rows.iter().filter(|r| r.support.is_some()).max_by_key(|r| {
                    r.released
                        .saturating_duration_since(r.support.unwrap_or(r.released))
                }),
            ),
        ] {
            if let Some(r) = sample {
                let [connect, header, proofs, body] = r.network;
                writeln!(out, "xrplite_direct_{name}_sequence {}", r.seq)?;
                for (phase, d) in [
                    ("connect", connect),
                    ("header", header),
                    ("proofs", proofs),
                    ("body", body),
                    ("locks", r.locks),
                    ("commit", r.commit),
                    ("prune", r.prune),
                ] {
                    writeln!(out, "xrplite_direct_{name}_{phase}_us {}", d.as_micros())?;
                }
                if let Some(t) = r.support {
                    writeln!(
                        out,
                        "xrplite_direct_{name}_support_to_unlock_us {}",
                        r.released.saturating_duration_since(t).as_micros()
                    )?;
                    writeln!(
                        out,
                        "xrplite_direct_{name}_before_attempt_us {}",
                        r.selection.saturating_duration_since(t).as_micros()
                    )?;
                }
            }
        }
        let mut values = Vec::with_capacity(rows.len());
        let mut phase =
            |name: &str, get: fn(&Publication) -> Option<Duration>| -> std::fmt::Result {
                values.clear();
                values.extend(rows.iter().filter_map(get).map(|v| v.as_millis()));
                values.sort_unstable();
                if !values.is_empty() {
                    for p in [50, 95, 99] {
                        let rank = (values.len() * p).div_ceil(100);
                        writeln!(out, "xrplite_direct_{name}_ms_p{p} {}", values[rank - 1])?;
                    }
                }
                Ok(())
            };
        phase("support_to_unlock", |r| {
            r.released.checked_duration_since(r.support?)
        })?;
        phase("before_attempt", |r| {
            r.selection.checked_duration_since(r.support?)
        })?;
        phase("connect", |r| Some(r.network[0]))?;
        phase("header", |r| Some(r.network[1]))?;
        phase("proofs", |r| Some(r.network[2]))?;
        phase("body", |r| Some(r.network[3]))?;
        phase("locks", |r| Some(r.locks))?;
        phase("commit", |r| Some(r.commit))?;
        phase("prune", |r| Some(r.prune))?;
        writeln!(
            out,
            "xrplite_direct_support_samples {}",
            rows.iter().filter(|r| r.support.is_some()).count()
        )
    }
}

#[test]
fn bounded_direct_window() {
    let latency = Latency::default();
    let start = Instant::now();
    for n in 0..=256 {
        let d = Duration::from_millis(n);
        latency.record(Publication {
            seq: 1000 + n as u32,
            support: (n != 1).then_some(start),
            selection: start + d,
            network: [d; 4],
            locks: d,
            commit: d,
            prune: d,
            released: start + d + Duration::from_millis(10),
        });
    }
    let mut rendered = String::new();
    latency.render(&mut rendered).unwrap();
    assert!(rendered.contains("xrplite_direct_latest_sequence 1256\n"));
    assert!(rendered.contains("xrplite_direct_slowest_header_us 256000\n"));
    assert!(rendered.contains("xrplite_direct_slowest_before_attempt_us 256000\n"));
    assert!(rendered.contains("xrplite_direct_samples 256\n"));
    assert!(rendered.contains("xrplite_direct_support_samples 255\n"));
    assert!(rendered.contains("xrplite_direct_header_ms_p95 244\n"));
    assert!(rendered.contains("xrplite_direct_support_to_unlock_ms_p99 264\n"));
}

#[test]
fn live_pressure_expires_without_another_publication() {
    let t = Instant::now();
    let latency = Latency::default();
    latency.record(Publication {
        seq: 1,
        support: Some(t),
        selection: t,
        network: [Duration::ZERO; 4],
        locks: Duration::ZERO,
        commit: Duration::ZERO,
        prune: Duration::ZERO,
        released: t + Duration::from_secs(3),
    });
    assert!(latency.recent_stall(t + Duration::from_secs(4)));
    assert!(!latency.recent_stall(t + Duration::from_secs(13)));
}
