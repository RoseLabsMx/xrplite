//! Startup only. Join both readers before making any coverage available.
use super::*;
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

impl Chain {
    pub(super) fn verify_retained(&mut self, log: log::Log) -> Result<()> {
        let segments: Vec<_> = self.ends.keys().copied().collect();
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(0);
        let start = Instant::now();
        let reported = AtomicUsize::new(0);
        let scan = || {
            let mut damaged = Vec::new();
            let mut buffer = Vec::new();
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
                let interval = (start.elapsed().as_secs() / 15) as usize;
                if reported.fetch_max(interval, Relaxed) < interval {
                    log.event(
                        log::Level::Info,
                        "Storage",
                        format_args!(
                            "Checked {} of {} retained bodies",
                            done.load(Relaxed),
                            self.entries.len()
                        ),
                    );
                }
            }
            damaged
        };
        let damaged = std::thread::scope(|scope| -> Result<_> {
            let other = if segments.len() > 1 {
                std::thread::Builder::new().spawn_scoped(scope, scan).ok()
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

#[cfg(test)]
mod tests {
    use super::*;
    const LOG: log::Log = log::Log {
        level: log::Level::Warn,
    };

    // Exercise only the guarded digest fast path. No synthetic trust decisions.
    fn fixture(paths: &support::Paths, groups: u32, size: usize) -> (Chain, Collector) {
        let (mut chain, c) = Chain::open(
            policy::Policy {
                root: paths.0.clone(),
                guard: paths.1.clone(),
                count: 360000,
                days: 15,
                freshness: 900,
                floor: 21,
                rounds: 2,
            },
            LOG,
        )
        .unwrap();
        let mut raw = vec![0; size];
        for group in 1..=groups {
            let mut f = File::create(chain.segment(group * 256)).unwrap();
            for i in 0..256 {
                let n = group * 256 + 255 - i;
                raw[..4].copy_from_slice(&n.to_be_bytes());
                f.write_all(&raw).unwrap();
                let mut header = [0; 118];
                header[..4].copy_from_slice(&n.to_be_bytes());
                chain
                    .insert(Entry {
                        h: Header::try_from(&header[..]).unwrap(),
                        offset: u64::from(i) * size as u64,
                        size,
                        support: n,
                        ids: vec![],
                        checksum: [0; 32],
                        body_digest: sha2::Sha256::digest(&raw).into(),
                    })
                    .unwrap();
            }
            f.sync_all().unwrap();
        }
        chain.sync_root().unwrap();
        (chain, c)
    }

    #[test]
    fn reversed_and_truncated_segments() {
        let d = support::Paths::new();
        let (mut s, _c) = fixture(&d, 3, 128);
        s.verify_retained(LOG).unwrap();
        assert!(s.repair.is_empty());
        for n in [256, 512, 768] {
            OpenOptions::new()
                .write(true)
                .open(s.segment(n))
                .unwrap()
                .set_len(255 * 128 + 1)
                .unwrap();
        }
        s.verify_retained(LOG).unwrap();
        assert_eq!(s.repair.into_iter().collect::<Vec<_>>(), [256, 512, 768]);
    }

    #[test]
    #[ignore = "512 MiB disposable retained body read comparison"]
    fn startup_scan_cost() {
        let d = support::Paths::new();
        let (mut s, _c) = fixture(&d, 16, 128 << 10);
        for sequential in [true, false, false, true, true, false] {
            let start = Instant::now();
            if sequential {
                // Original sequence-order scan on the identical synced files.
                let mut file = None;
                for (&n, e) in &s.entries {
                    if n % 256 == 0 {
                        file = Some(File::open(s.segment(n)).unwrap());
                    }
                    let f = file.as_mut().unwrap();
                    let mut raw = vec![0; e.size];
                    f.seek(SeekFrom::Start(e.offset)).unwrap();
                    f.read_exact(&mut raw).unwrap();
                    assert_eq!(sha2::Sha256::digest(&raw)[..], e.body_digest);
                }
            } else {
                s.verify_retained(LOG).unwrap();
                assert!(s.repair.is_empty());
            }
            eprintln!(
                "512 MiB, sequence order {sequential}, {} ms",
                start.elapsed().as_millis()
            );
        }
    }
}
