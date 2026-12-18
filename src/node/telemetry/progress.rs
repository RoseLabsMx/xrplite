//! Net growth of publishable coverage includes both advancing ends of the range.
use crate::*;
use std::{collections::VecDeque, fmt::Write};

#[derive(Clone, Copy)]
pub struct Point {
    pub at: Instant,
    pub committed: u64,
    pub pending: f64,
    pub count: u32,
    pub span: u32,
    pub target: u32,
    pub days: u32,
}
impl Point {
    pub fn read(st: &chain::Chain, stats: &super::acquisition::Acquisition) -> Option<Self> {
        if st.pending.is_some() {
            return None;
        }
        let first = *st.coverage().ok()??.start();
        let confirmed = st.through.saturating_sub(2);
        let count = confirmed.saturating_sub(first);
        let span = if count == 0 {
            0
        } else {
            st.header(confirmed)
                .ok()?
                .close_time()
                .checked_sub(st.header(first).ok()?.close_time())?
        };
        let at = Instant::now();
        let committed = stats
            .get(super::acquisition::Work::History)
            .committed
            .load(std::sync::atomic::Ordering::Relaxed);
        Some(Self {
            at,
            committed,
            pending: stats.pending_work(first.saturating_sub(1), at),
            count,
            span,
            target: st.policy.count,
            days: st.policy.days,
        })
    }
    pub(super) fn complete(self) -> bool {
        self.count >= self.target
            && self
                .days
                .checked_mul(86400)
                .is_some_and(|goal| self.span > goal)
    }
    fn eta(self, old: Self) -> Option<u64> {
        if self.complete() {
            return Some(0);
        }
        let commits = self.committed.checked_sub(old.committed)?;
        if commits == 0 || self.count <= old.count {
            return None;
        }
        let elapsed = self.at.duration_since(old.at).as_secs_f64();
        // Adjust only the slope, never the remaining verified distance.
        // Differencing removes work as it becomes durable. Limit the impact
        // of a partial download, aborted decode or dropped buffer.
        let growth = f64::from(self.count - old.count);
        let bound = growth.min(commits as f64) * 0.5;
        let scale = 1. + (self.pending - old.pending).clamp(-bound, bound) / growth;
        let estimate = |have: u32, before: u32, goal: u32| {
            if have >= goal {
                Some(0)
            } else if have <= before {
                None
            } else {
                Some(
                    (elapsed * f64::from(goal - have) / (f64::from(have - before) * scale)).ceil()
                        as u64,
                )
            }
        };
        // Chain::enough uses a strict time cutoff and protects two successors.
        Some(estimate(self.count, old.count, self.target)?.max(estimate(
            self.span,
            old.span,
            self.days.checked_mul(86400)?.checked_add(1)?,
        )?))
    }
}

#[derive(Default)]
pub struct Window(VecDeque<Point>);
impl Window {
    pub fn update(&mut self, point: Option<Point>, out: &mut String) -> Option<u64> {
        let Some(p) = point else {
            self.0.clear();
            return None;
        };
        if self
            .0
            .back()
            .is_some_and(|last| p.at.duration_since(last.at).as_secs() > 15)
        {
            self.0.clear();
        }
        self.0.push_back(p);
        while self.0.len() > 181
            || self
                .0
                .get(1)
                .is_some_and(|q| p.at.saturating_duration_since(q.at) >= Duration::from_secs(900))
        {
            self.0.pop_front();
        }
        let mut eta = p.complete().then_some(0);
        let mut stalled = false;
        for seconds in [60, 300] {
            let Some(old) = self
                .0
                .iter()
                .rev()
                .find(|q| p.at.duration_since(q.at).as_secs() >= seconds)
            else {
                continue;
            };
            let elapsed = p.at.duration_since(old.at).as_secs_f64();
            let rate =
                (p.committed.saturating_sub(old.committed) as f64 * 1000. / elapsed).round() as u64;
            let growth = i64::from(p.count) - i64::from(old.count);
            let _ = writeln!(
                out,
                "xrplite_history_milliledgers_per_second_{seconds}s {rate}"
            );
            let _ = writeln!(out, "xrplite_history_growth_{seconds}s {growth}");
            if seconds == 300 && p.committed == old.committed && p.pending <= old.pending {
                stalled = true;
            }
        }
        if !stalled
            && let Some(old) = self.0.front()
            && p.at.saturating_duration_since(old.at) >= Duration::from_secs(60)
        {
            eta = p.eta(*old);
        }
        if let Some(t) = eta {
            let _ = writeln!(out, "xrplite_history_eta_seconds {t}");
        }
        eta
    }
}

#[test]
fn both_floors_and_live_growth() {
    let start = Instant::now();
    let old = Point {
        at: start,
        committed: 0,
        pending: 0.,
        count: 10,
        span: 40,
        target: 310,
        days: 1,
    };
    let mut p = Point {
        at: start + Duration::from_secs(60),
        committed: 45,
        count: 70,
        span: 280,
        ..old
    };
    assert_eq!(p.eta(old), Some(21531));
    p.span = 86400;
    assert_eq!(p.eta(old), Some(240));
    p.count = 310;
    assert_eq!(p.eta(old), Some(1));
    assert_eq!(p.eta(p), None);
    p.span += 1;
    assert_eq!(p.eta(old), Some(0));

    let mut w = Window::default();
    let mut out = String::new();
    for i in 0..=60 {
        out.clear();
        w.update(
            Some(Point {
                at: start + Duration::from_secs(i * 5),
                committed: i * 5,
                count: 10 + i as u32 * 6,
                ..old
            }),
            &mut out,
        );
    }
    assert!(out.contains("growth_60s 72\n"));
    assert!(out.contains("milliledgers_per_second_300s 1000\n"));
    assert!(!out.contains("eta_seconds"));
    w.update(None, &mut out);
    assert!(w.0.is_empty());
}

#[test]
fn archive_eta_smooths_bursts_without_claiming_coverage() {
    let t = Instant::now();
    let old = Point {
        at: t,
        committed: 0,
        pending: 0.,
        count: 1,
        span: 100000,
        target: 401,
        days: 1,
    };
    let mut p = Point {
        at: t + Duration::from_secs(60),
        count: 101,
        ..old
    };
    assert_eq!(p.eta(old), None); // live growth alone
    p.committed = 100;
    assert_eq!(p.eta(old), Some(180));
    p.pending = 5000.;
    assert_eq!(p.eta(old), Some(120));
    assert!(!p.complete());
    p.pending = 0.;
    assert_eq!(
        p.eta(Point {
            pending: 50.,
            ..old
        }),
        Some(360)
    );
    let mut w = Window::default();
    let mut out = String::new();
    for i in 0..=180 {
        p.at = t + Duration::from_secs(i * 5);
        p.count = 1 + i as u32;
        p.committed = i.min(120);
        let eta = w.update(Some(p), &mut out);
        if i == 179 {
            assert_eq!(eta, Some(1105));
        }
        if i == 180 {
            assert_eq!(eta, None);
        }
    }
    p.count = p.target;
    assert_eq!(w.update(Some(p), &mut out), Some(0));
    w.update(None, &mut out);
    assert_eq!(w.update(Some(p), &mut out), Some(0));
}
