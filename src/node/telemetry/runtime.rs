//! Process lifetime and sampled state. Never used for admission.
use crate::*;
use std::{fmt::Write, sync::OnceLock};

#[derive(Default)]
pub struct Runtime {
    started: OnceLock<(Instant, u64, u64)>,
    ready: OnceLock<u64>,
}
fn ms(duration: Duration) -> u64 {
    duration.as_millis().try_into().unwrap_or(u64::MAX)
}
impl Runtime {
    pub fn start(&self, start: Instant) {
        let elapsed = start.elapsed();
        let timestamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .saturating_sub(elapsed);
        let _ = self.started.set((start, ms(timestamp), ms(elapsed)));
    }
    pub fn observe(&self, ready: bool) {
        if ready && let Some((start, ..)) = self.started.get() {
            self.ready.get_or_init(|| ms(start.elapsed()));
        }
    }
    pub fn render(&self, out: &mut String) -> Result<()> {
        if let Some((start, stamp, startup)) = self.started.get() {
            writeln!(out, "xrplite_process_start_ms {stamp}")?;
            writeln!(out, "xrplite_uptime_ms {}", ms(start.elapsed()))?;
            writeln!(out, "xrplite_startup_ms {startup}")?;
        }
        if let Some(first) = self.ready.get() {
            writeln!(out, "xrplite_first_ready_ms {first}")?;
        }
        Ok(())
    }
}
#[derive(Default)]
pub(super) struct Transitions {
    pressure: chain::Pressure,
    changes: u64,
    join: Option<Instant>,
    repair: Option<Instant>,
    risk: Option<xrplite::protocol::MajorityRisk>,
}
impl Transitions {
    pub(super) fn sample(
        &mut self,
        st: &chain::Chain,
        out: &mut String,
    ) -> Option<xrplite::protocol::MajorityRisk> {
        if self.pressure != st.pressure {
            self.changes = self.changes.saturating_add(1);
            self.pressure = st.pressure;
        }
        let _ = writeln!(out, "xrplite_pressure_changes_total {}", self.changes);
        for (name, begin, active) in [
            ("join", &mut self.join, st.pending.is_some()),
            ("repair", &mut self.repair, !st.repair.is_empty()),
        ] {
            if !active {
                *begin = None;
            }
            let seconds = if active {
                begin.get_or_insert_with(Instant::now).elapsed().as_secs()
            } else {
                0
            };
            let _ = writeln!(out, "xrplite_{name}_pending_seconds {seconds}");
        }
        let current = st.majority_risk();
        let changed = current != self.risk;
        self.risk = current;
        current.filter(|r| changed && (r.unreviewed > 0 || r.malformed))
    }
}
