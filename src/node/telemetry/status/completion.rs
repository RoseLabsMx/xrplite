//! One process-local observation. Avoid inferring duration across restarts.
use super::*;
use std::fs;

pub(super) fn sizes(root: &Path) -> Option<(u64, u64)> {
    let mut journal = 0u64;
    let mut segments = 0u64;
    for entry in fs::read_dir(root).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if matches!(name, "observations" | "observations.v1")
            || name
                .strip_prefix("ledger-")
                .and_then(|s| s.strip_suffix(".bin"))
                .is_some_and(|s| s.parse::<u32>().is_ok())
        {
            let metadata = entry.metadata().ok()?;
            if !metadata.is_file() {
                return None;
            }
            let total = if name.starts_with("ledger-") {
                &mut segments
            } else {
                &mut journal
            };
            *total = total.checked_add(metadata.len())?;
        }
    }
    Some((journal, segments))
}
fn store_bytes(root: &Path) -> Option<u64> {
    let (journal, segments) = sizes(root)?;
    journal.checked_add(segments)
}

#[derive(Default)]
pub(super) struct Completion {
    first: Option<Point>,
    initial_rss: Option<u64>,
    peak: Option<u64>,
    done: bool,
}
impl Completion {
    pub(super) fn sample(&mut self, point: Option<Point>, rss: Option<u64>) -> Option<String> {
        if self.done {
            return None;
        }
        if self.initial_rss.is_none() {
            self.initial_rss = rss;
        }
        self.peak = self.peak.max(rss);
        let p = point?;
        let first = *self.first.get_or_insert(p);
        if !p.complete() {
            return None;
        }
        self.done = true;
        let elapsed = p.at.saturating_duration_since(first.at).as_secs_f64();
        let commits = p.committed.saturating_sub(first.committed);
        let observation = if elapsed > 0. {
            format!(
                "Reached retention floors from {} ledgers in {elapsed:.1}s, {commits} optional commits ({:.2}/s)",
                first.count,
                commits as f64 / elapsed
            )
        } else {
            "Retention floors already met at first observation".to_owned()
        };
        let show = |v: Option<u64>| v.map_or_else(|| "unknown".to_owned(), |n| n.to_string());
        Some(format!(
            "{observation}. Sampled RSS bytes initial {}, peak {}, final {}",
            show(self.initial_rss),
            show(self.peak),
            show(rss)
        ))
    }
    pub(super) fn report(&mut self, point: Option<Point>, rss: Option<u64>, root: &Path, log: Log) {
        if let Some(summary) = self.sample(point, rss) {
            let size = store_bytes(root).map_or_else(|| "unknown".to_owned(), |n| n.to_string());
            log.event(
                Info,
                "Backfill",
                format_args!("{summary}. Journal and segment bytes {size}"),
            );
        }
    }
}

#[test]
fn strict_floors_once_and_restart() {
    let mut tracker = Completion::default();
    let mut p = Point {
        at: Instant::now(),
        count: 10,
        span: 86401,
        target: 110,
        days: 1,
        committed: 4,
        pending: 0.,
    };
    assert!(tracker.sample(Some(p), Some(30)).is_none());
    p.at += Duration::from_secs(10);
    p.count = 110;
    p.span = 86400;
    p.committed = 94;
    assert!(tracker.sample(Some(p), Some(80)).is_none());
    assert!(tracker.sample(None, Some(85)).is_none());
    p.span += 1;
    let line = tracker.sample(Some(p), Some(60)).unwrap();
    assert!(line.contains("90 optional commits (9.00/s)"));
    assert!(line.contains("initial 30, peak 85, final 60"));
    assert!(tracker.sample(Some(p), None).is_none());
    assert!(
        Completion::default()
            .sample(Some(p), None)
            .unwrap()
            .contains("already met")
    );
}
#[test]
fn only_measure_store_files() {
    let paths = support::Paths::new();
    fs::create_dir(&paths.0).unwrap();
    for name in ["observations", "ledger-42.bin", "ledger-a.bin", "unrelated"] {
        fs::write(paths.0.join(name), b"data").unwrap();
    }
    assert_eq!(store_bytes(&paths.0), Some(8));
}
