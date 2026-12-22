//! Startup only. Join both readers before making any coverage available.
use super::*;
use std::{
    collections::BTreeSet,
    os::unix::fs::MetadataExt,
    path::PathBuf,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
};

#[derive(Clone, Debug)]
pub(super) struct Region {
    pub(super) n: u32,
    pub(super) offset: u64,
    pub(super) size: usize,
    pub(super) digest: [u8; 32],
}

#[derive(PartialEq, Eq)]
pub(super) struct Stamp(u64, u64, u64, i64, i64, i64, i64);
impl Stamp {
    fn read(f: &File) -> Option<Self> {
        let m = f.metadata().ok()?;
        m.is_file().then(|| Self::from_metadata(&m))
    }
    pub(super) fn from_metadata(m: &std::fs::Metadata) -> Self {
        Self(
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime(),
            m.mtime_nsec(),
            m.ctime(),
            m.ctime_nsec(),
        )
    }
}

fn open(path: &Path) -> Option<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()
}

// The only successful fast path checks every exact body against the
// digest from its authenticated journal frame, in physical file order.
fn check(file: &mut File, regions: &[Region], buffer: &mut Vec<u8>, mut mismatch: impl FnMut(u32)) {
    let Ok(layout) = segment::Layout::read(file) else {
        for row in regions {
            mismatch(row.n);
        }
        return;
    };
    if layout.versioned() {
        for e in regions {
            if layout.load(file, e.n, e.offset, e.size, buffer).is_err()
                || sha2::Sha256::digest(&*buffer)[..] != e.digest
            {
                mismatch(e.n);
            }
        }
        return;
    }
    let mut cursor = None;
    for e in regions {
        if buffer.len() < e.size {
            buffer.resize(e.size, 0);
        }
        let raw = &mut buffer[..e.size];
        if (cursor != Some(e.offset) && file.seek(SeekFrom::Start(e.offset)).is_err())
            || file.read_exact(raw).is_err()
        {
            cursor = None;
            mismatch(e.n);
            continue;
        }
        cursor = e.offset.checked_add(e.size as u64);
        if sha2::Sha256::digest(raw)[..] != e.digest {
            mismatch(e.n);
        }
    }
}

#[derive(Default)]
pub(super) struct Progress {
    pub index_time: Duration,
    pub ready: BTreeSet<u32>,
    results: BTreeMap<u32, Arc<OnceLock<Stamp>>>,
}
impl Progress {
    pub fn retire(&mut self, segment: u32) {
        self.ready.remove(&segment);
        self.results.remove(&segment);
    }
    pub fn completed(self, chain: &Chain) -> BTreeSet<u32> {
        // A stamp can invalidate a successful check within this open only.
        // No stamp is persisted or used instead of hashing a segment.
        self.results
            .into_iter()
            .filter_map(|(segment, result)| {
                let stamp = result.get()?;
                let file = open(&chain.segment(segment * 256))?;
                (Stamp::read(&file)?.eq(stamp)).then_some(segment)
            })
            .collect()
    }
}

struct Job {
    path: PathBuf,
    regions: Vec<Region>,
    result: Arc<OnceLock<Stamp>>,
}
impl Job {
    fn run(self, buffer: &mut Vec<u8>) {
        let Some(mut file) = open(&self.path) else {
            return;
        };
        let Some(before) = Stamp::read(&file) else {
            return;
        };
        let mut ok = self.regions.len() == 256;
        check(&mut file, &self.regions, buffer, |_| ok = false);
        if ok && Stamp::read(&file).as_ref() == Some(&before) {
            let _ = self.result.set(before);
        }
    }
}

#[derive(Default)]
pub(super) struct Worker {
    queued: Arc<AtomicBool>,
    sender: Option<mpsc::SyncSender<Job>>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Worker {
    // Never wait for disk in the replay loop. At most one in progress and
    // one queued. Only segment numbers wait for a free slot.
    pub fn offer(&mut self, chain: &mut Chain) {
        if self.queued.load(Relaxed) {
            return;
        }
        let Some(segment) = chain.replay_index.as_mut().and_then(|p| p.ready.pop_last()) else {
            return;
        };
        if self.sender.is_none() {
            let (tx, rx) = mpsc::sync_channel::<Job>(1);
            let queued = self.queued.clone();
            self.thread = std::thread::Builder::new()
                .name("recovery-read".into())
                .spawn(move || {
                    let mut buffer = Vec::new();
                    for job in rx {
                        queued.store(false, Relaxed);
                        job.run(&mut buffer);
                    }
                })
                .ok();
            self.sender = Some(tx);
        }
        let result = Arc::new(OnceLock::new());
        let job = Job {
            path: chain.segment(segment * 256),
            regions: chain.regions(segment),
            result: result.clone(),
        };
        self.queued.store(true, Relaxed);
        if let Some(tx) = &self.sender
            && tx.try_send(job).is_ok()
            && let Some(progress) = &mut chain.replay_index
        {
            progress.results.insert(segment, result);
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.sender.take();
        if let Some(worker) = self.thread.take() {
            // Unfinished or failed jobs have no success marker and will be
            // scanned normally after replay.
            let _ = worker.join();
        }
    }
}

impl Chain {
    pub(super) fn regions(&self, segment: u32) -> Vec<Region> {
        let base = segment * 256;
        let mut rows: Vec<_> = self
            .entries
            .range(base..=base + 255)
            .map(|(&n, e)| Region {
                n,
                offset: e.offset,
                size: e.size,
                digest: e.body_digest,
            })
            .collect();
        rows.sort_unstable_by_key(|r| r.offset);
        rows
    }
    #[cfg(test)]
    pub(super) fn verify_retained(&mut self, log: log::Log) -> Result<()> {
        self.verify_remaining(log, &BTreeSet::new())
    }
    pub(super) fn verify_remaining(
        &mut self,
        log: log::Log,
        completed: &BTreeSet<u32>,
    ) -> Result<()> {
        let segments: Vec<_> = self
            .ends
            .keys()
            .filter(|n| !completed.contains(n))
            .copied()
            .collect();
        let next = AtomicUsize::new(0);
        let done = AtomicUsize::new(completed.len() * 256);
        let start = Instant::now();
        let reported = AtomicUsize::new(0);
        let scan = || {
            let mut damaged = Vec::new();
            let mut buffer = Vec::new();
            while let Some(&segment) = segments.get(next.fetch_add(1, Relaxed)) {
                let entries = self.regions(segment);
                let mut retry = |n| {
                    // Repaired bodies can have another valid traversal order.
                    if self.body(n).is_err() {
                        damaged.push(n);
                    }
                };
                if let Some(mut file) = open(&self.segment(segment * 256)) {
                    check(&mut file, &entries, &mut buffer, retry);
                } else {
                    for e in &entries {
                        retry(e.n);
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

    fn run_early(s: &mut Chain, segment: u32) {
        s.replay_index
            .get_or_insert_with(Progress::default)
            .ready
            .insert(segment);
        let mut worker = Worker::default();
        worker.offer(s);
        drop(worker);
    }

    #[test]
    fn early_results_are_scoped_to_the_retained_file() {
        let d = support::Paths::new();
        let (mut s, _c) = fixture(&d, 5, 128);
        // Bad digest, replaced after checking, retired, valid and missing.
        let corrupt = |n| {
            OpenOptions::new()
                .write(true)
                .open(s.segment(n))
                .unwrap()
                .write_all(&[0xff; 4])
                .unwrap();
        };
        corrupt(256);
        std::fs::remove_file(s.segment(1280)).unwrap();
        for segment in 1..=5 {
            run_early(&mut s, segment);
        }
        let replacement = d.0.join("replacement");
        std::fs::write(&replacement, vec![0xff; 256 * 128]).unwrap();
        std::fs::rename(replacement, s.segment(512)).unwrap();
        let mut progress = s.replay_index.take().unwrap();
        progress.retire(3);
        let completed = progress.completed(&s);
        assert_eq!(completed, BTreeSet::from([4]));
        s.verify_remaining(LOG, &completed).unwrap();
        assert!(s.coverage().is_err());
        assert_eq!(s.repair.len(), 513);
        assert!(s.repair.contains(&511) && s.repair.contains(&512) && s.repair.contains(&1280));
    }

    #[test]
    fn replay_error_joins_scan_and_releases_locks() {
        let d = support::Paths::new();
        let (mut s, mut c) = fixture(&d, 1, 128);
        let policy = s.policy.clone();
        c.record(6, now().unwrap(), &[]).unwrap();
        drop(c);
        let mut worker = Worker::default();
        s.replay_index = Some(Progress::default());
        s.replay_index.as_mut().unwrap().ready.insert(1);
        let chain = &mut s;
        let error = journal::Journal::open_profiled(&policy, journal::Mode::Run, move |_| {
            worker.offer(chain);
            Err("stop replay".into())
        });
        assert!(error.is_err());
        assert_eq!(s.replay_index.take().unwrap().completed(&s).len(), 1);
        assert!(Chain::open(policy, LOG).is_ok());
    }

    #[test]
    #[ignore = "512 MiB and 8192 verified public signatures, sequential vs overlapped"]
    fn startup_overlap_cost() {
        let d = support::Paths::new();
        let (mut s, mut collector) = fixture(&d, 16, 128 << 10);
        let mut raw = vec![2];
        raw.extend(now().unwrap().to_be_bytes());
        raw.extend(include_bytes!("../../../../tests/fixtures/109037289.val"));
        let j = collector.journal.as_mut().unwrap();
        for _ in 0..128 {
            j.append_group(&[raw.as_slice(); 64]).unwrap();
        }
        drop(collector);
        let policy = s.policy.clone();
        for overlap in [false, true, true, false, false, true] {
            let start = Instant::now();
            let mut worker = Worker::default();
            let mut events = 0;
            s.replay_index = Some(Progress::default());
            // Make one synced segment eligible every 512 signature checks.
            // No synthetic anchor ever reaches Chain::open or RPC.
            let j = journal::Journal::open(&policy, |frame| {
                Validation::verify(&frame[5..])?;
                if events % 512 == 0 {
                    s.replay_index
                        .as_mut()
                        .unwrap()
                        .ready
                        .insert(16 - events / 512);
                }
                if overlap {
                    worker.offer(&mut s);
                }
                events += 1;
                Ok(())
            })
            .unwrap();
            drop(worker);
            let completed = s.replay_index.take().unwrap().completed(&s);
            s.verify_remaining(LOG, &completed).unwrap();
            assert!(s.repair.is_empty());
            assert_eq!(events, 8192);
            eprintln!(
                "overlap {overlap}, {} of 16 scanned early, {} ms",
                completed.len(),
                start.elapsed().as_millis()
            );
            drop(j);
        }
    }

    #[test]
    #[ignore = "CPU scaling only, 38.5 GiB logical reads from repeated warm test data"]
    fn startup_retention_cost() {
        const COUNT: u32 = 360_227;
        const SIZE: usize = 114_777;
        let body = vec![42; SIZE];
        let digest: [u8; 32] = sha2::Sha256::digest(&body).into();
        for overlap in [false, true] {
            let d = support::Paths::new();
            let (mut s, _c) = fixture(&d, 0, SIZE);
            // Duplicate one disposable file's directory entry. This tests
            // logical read and hash CPU, never cold storage throughput.
            let template = d.0.join("sample");
            let mut file = File::create(&template).unwrap();
            for _ in 0..256 {
                file.write_all(&body).unwrap();
            }
            file.sync_all().unwrap();
            drop(file);
            for group in 0..COUNT.div_ceil(256) {
                std::fs::hard_link(&template, s.segment(group * 256)).unwrap();
            }
            s.sync_root().unwrap();
            let mut worker = Worker::default();
            s.replay_index = Some(Progress::default());
            let start = Instant::now();
            for n in (0..COUNT).rev() {
                let mut header = [0; 118];
                header[..4].copy_from_slice(&n.to_be_bytes());
                let mut ids: Vec<_> = (0..100)
                    .map(|i| {
                        (u64::from(n) * 100 + i)
                            .wrapping_mul(0x9e3779b97f4a7c15)
                            .to_be_bytes()
                    })
                    .collect();
                ids.sort_unstable();
                s.insert(Entry {
                    h: Header::try_from(&header[..]).unwrap(),
                    offset: u64::from((n | 255).min(COUNT - 1) - n) * SIZE as u64,
                    size: SIZE,
                    support: n,
                    ids,
                    checksum: [0; 32],
                    body_digest: digest,
                })
                .unwrap();
                if n % 2 == 0 {
                    Validation::verify(include_bytes!("../../../../tests/fixtures/109037289.val"))
                        .unwrap();
                }
                if overlap {
                    worker.offer(&mut s);
                }
            }
            drop(worker);
            let progress = s.replay_index.take().unwrap();
            let index = progress.index_time;
            let completed = progress.completed(&s);
            let replay = start.elapsed();
            s.verify_remaining(LOG, &completed).unwrap();
            assert!(s.repair.is_empty());
            assert_eq!(s.transactions, COUNT as usize * 100);
            eprintln!(
                "overlap {overlap}, {COUNT} bodies, {} checked early, index {index:?}, insert and signature loop {replay:?}, total {:?}",
                completed.len() * 256,
                start.elapsed()
            );
        }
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
