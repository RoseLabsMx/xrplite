//! Net growth of publishable coverage includes both advancing ends of the range.
use crate::*;
use std::{collections::VecDeque, fmt::Write};

#[derive(Clone, Copy)]
pub struct Point {
    pub at: Instant,
    pub committed: u64,
    pub count: u32,
    pub span: u32,
    pub target: u32,
    pub days: u32,
}
impl Point {
    pub fn read(st: &chain::Chain, committed: u64) -> Option<Self> {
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
        Some(Self {
            at: Instant::now(),
            committed,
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
        let elapsed = self.at.duration_since(old.at).as_secs_f64();
        let estimate = |have: u32, before: u32, goal: u32| {
            if have >= goal {
                Some(0)
            } else if have <= before {
                None
            } else {
                Some((elapsed * f64::from(goal - have) / f64::from(have - before)).ceil() as u64)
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
        while self.0.len() > 61 {
            self.0.pop_front();
        }
        let mut eta = None;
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
