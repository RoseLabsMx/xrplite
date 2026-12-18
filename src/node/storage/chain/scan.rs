//! Startup only. Join both readers before making any coverage available.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

impl Chain {
    pub(super) fn verify_retained(&mut self, log: log::Log) -> Result<()> {
        let segments: Vec<_> = self.ends.keys().copied().collect();
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let scan = || {
            let mut damaged = Vec::new();
            let mut buffer = Vec::new();
            let mut report = Instant::now();
            while let Some(&segment) = segments.get(next.fetch_add(1, Relaxed)) {
                let base = segment * 256;
                let mut entries: Vec<_> = self.entries.range(base..=base + 255).collect();
                // History normally arrives backwards. Mixed live and history
                // segments need the guarded offset, not sequence order.
                entries.sort_unstable_by_key(|(_, e)| e.offset);
                let mut file = OpenOptions::new()
                    .read(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(self.segment(base))
                    .ok();
                let mut cursor = Some(0);
                for &(&n, e) in &entries {
                    let matched = file.as_mut().is_some_and(|f| {
                        if buffer.len() < e.size {
                            buffer.resize(e.size, 0);
                        }
                        let raw = &mut buffer[..e.size];
                        if (cursor != Some(e.offset) && f.seek(SeekFrom::Start(e.offset)).is_err())
                            || f.read_exact(raw).is_err()
                        {
                            cursor = None;
                            return false;
                        }
                        cursor = e.offset.checked_add(e.size as u64);
                        sha2::Sha256::digest(raw)[..] == e.body_digest
                    });
                    // A repaired body can have a different valid traversal order.
                    if !matched && self.body(n).is_err() {
                        damaged.push(n);
                    }
                }
                done.fetch_add(entries.len(), Relaxed);
                if report.elapsed() >= Duration::from_secs(15) {
                    log.event(
                        log::Level::Info,
                        "Storage",
                        format_args!(
                            "Checked {} of {} retained bodies",
                            done.load(Relaxed),
                            self.entries.len()
                        ),
                    );
                    report = Instant::now();
                }
            }
            damaged
        };
        let damaged = std::thread::scope(|scope| -> Result<_> {
            let other = if segments.len() > 1 {
                std::thread::Builder::new().spawn_scoped(scope, &scan).ok()
            } else {
                None
            };
            let mut bad = scan();
            if let Some(worker) = other {
                bad.extend(worker.join().map_err(|_| "body scan interrupted")?);
            }
            Ok(bad)
        })?;
        require(
            done.load(Relaxed) == self.entries.len(),
            "incomplete segment scan",
        )?;
        self.repair.extend(damaged);
        Ok(())
    }
}
