//! Authenticated local decisions and a single copy of every committed body.
#[cfg(test)]
mod body_cost;
mod maintenance;
mod replace;
mod replay;
mod scan;
mod segment;
mod snapshot;
use crate::*;
use live::Collector;
use std::{
    collections::BTreeMap,
    fs::{File, OpenOptions},
    io::{Seek, SeekFrom},
    ops::RangeInclusive,
    os::unix::fs::OpenOptionsExt,
};
use xrplite::{
    LedgerHash, RawLedgerHeader as Header,
    body::Body,
    evidence::{History, Manifest, Validation},
    quorum::ParentProofs,
};
struct Entry {
    h: Header,
    offset: u64,
    size: usize,
    support: u32,
    ids: Vec<[u8; 8]>,
    checksum: [u8; 32],
    body_digest: [u8; 32],
}
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub enum Pressure {
    #[default]
    Normal,
    HistoryPaused,
    BodiesPaused,
}
impl Pressure {
    fn update(self, data: u64, guard: u64) -> Self {
        let resume = self == Self::BodiesPaused;
        if data <= (if resume { 2 } else { 1 }) << 30
            || guard <= (if resume { 384 } else { 256 }) << 20
        {
            Self::BodiesPaused
        } else if data <= (if self == Self::Normal { 4 } else { 5 }) << 30 {
            Self::HistoryPaused
        } else {
            Self::Normal
        }
    }
    pub fn explain(self) -> &'static str {
        match self {
            Self::Normal => "Disk space sufficient. Fetches enabled",
            Self::HistoryPaused => "Disk space low. Older history paused",
            Self::BodiesPaused => "Disk reserve reached. Body acquisition paused",
        }
    }
}
#[test]
fn reserve_hysteresis() {
    use Pressure::*;
    let g = 1 << 30;
    assert_eq!(Normal.update(4 * g, g), HistoryPaused);
    assert_eq!(HistoryPaused.update(5 * g, g), HistoryPaused);
    assert_eq!(HistoryPaused.update(6 * g, g), Normal);
    assert_eq!(Normal.update(8 * g, g / 4), BodiesPaused);
    assert_eq!(BodiesPaused.update(2 * g, g), BodiesPaused);
    assert_eq!(BodiesPaused.update(3 * g, g), HistoryPaused);
}
pub struct Chain {
    pub pressure: Pressure,
    pub policy: policy::Policy,
    entries: BTreeMap<u32, Entry>,
    versioned: bool,
    ends: BTreeMap<u32, u64>,
    pub through: u32,
    pub signing_time: Option<(u32, u32)>,
    parent_rules: Option<xrplite::protocol::Rules>,
    pub pending: Option<u32>,
    pub previous_signing_time: Option<(u32, u32)>,
    pub failed: bool,
    pub repair: std::collections::BTreeSet<u32>,
    cursor: u32,
    hashes: BTreeMap<[u8; 32], u32>,
    index: locator::Index,
    transactions: usize,
    replay_index: Option<scan::Progress>,
    pub filled: u64,
}
fn part<'a>(data: &mut &'a [u8], n: usize) -> Result<&'a [u8]> {
    let (v, left) = data.split_at_checked(n).ok_or("truncated decision")?;
    *data = left;
    Ok(v)
}
fn num(data: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_be_bytes(part(data, 4)?.try_into()?))
}
fn path(data: &mut &[u8]) -> Result<Vec<Vec<u8>>> {
    let n = num(data)?;
    require(n <= 65, "proof depth")?;
    (0..n)
        .map(|_| {
            let size = num(data)?;
            require(size <= 65569, "proof length")?;
            Ok(part(data, size as usize)?.to_vec())
        })
        .collect()
}
fn add_path(out: &mut Vec<u8>, path: &[Vec<u8>]) {
    out.extend((path.len() as u32).to_be_bytes());
    for node in path {
        out.extend((node.len() as u32).to_be_bytes());
        out.extend(node)
    }
}
impl Chain {
    pub fn open(policy: policy::Policy, log: log::Log) -> Result<(Self, Collector)> {
        let (chain, collector, _) = Self::recover(policy, log, journal::Mode::Run)?;
        Ok((chain, collector))
    }
    fn recover(
        policy: policy::Policy,
        log: log::Log,
        mode: journal::Mode,
    ) -> Result<(Self, Collector, maintenance::Plan)> {
        let pins = policy::PINS
            .iter()
            .map(|k| k.parse())
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let mut c = Collector::new(History::new(&pins, 0, u32::MAX)?, 1, policy.floor, log);
        c.log.level = log::Level::Warn;
        c.freshness = policy.freshness;
        let mut s = Self {
            pressure: Pressure::Normal,
            policy: policy.clone(),
            entries: Default::default(),
            versioned: false,
            ends: Default::default(),
            through: 0,
            signing_time: None,
            parent_rules: None,
            pending: None,
            previous_signing_time: None,
            failed: false,
            repair: Default::default(),
            cursor: 0,
            hashes: Default::default(),
            index: Default::default(),
            transactions: 0,
            replay_index: Some(scan::Progress::default()),
            filled: 0,
        };
        let start = Instant::now();
        log.event(
            log::Level::Info,
            "Storage",
            format_args!("Authenticating and replaying guarded journal"),
        );
        let mut profile = replay::Profile::default();
        let mut plan = maintenance::Plan::default();
        let (j, timing) = {
            let (chain, collector, profile) = (&mut s, &mut c, &mut profile);
            let plan = &mut plan;
            let mut worker = scan::Worker::default();
            journal::Journal::open_profiled(&policy, mode, move |raw| {
                if let Some((segment, regions)) = profile.event(chain, collector, raw)?
                    && mode != journal::Mode::Run
                {
                    plan.retired(chain, segment, &regions)?;
                }
                worker.offer(chain);
                Ok(())
            })?
        };
        s.versioned = j.versioned();
        let progress = s.replay_index.take().ok_or("missing replay state")?;
        profile.report(log, &timing, progress.index_time, s.transactions);
        require(c.last_event <= now()?, "clock behind journal")?;
        let replay_elapsed = start.elapsed();
        let scan = Instant::now();
        let completed = progress.completed(&s);
        let bytes: u64 = s.entries.values().map(|e| e.size as u64).sum();
        log.event(
            log::Level::Info,
            "Storage",
            format_args!(
                "Journal replay and indexes took {} ms. Of {} retained bodies ({} bytes), {} checked during replay",
                replay_elapsed.as_millis(),
                s.entries.len(),
                bytes,
                completed.len() * 256
            ),
        );
        s.verify_remaining(log, &completed)?;
        log.event(
            log::Level::Info,
            "Storage",
            format_args!(
                "Remaining body scan took {} ms, {} awaiting repair. Total recovery {} ms",
                scan.elapsed().as_millis(),
                s.repair.len(),
                start.elapsed().as_millis()
            ),
        );
        if mode == journal::Mode::Run {
            for &group in s.ends.keys() {
                let base = group * 256;
                let damaged = s.repair.range(base..=base + 255).next().is_some();
                if damaged && !s.segment(base).try_exists()? {
                    continue;
                }
                let rows = if damaged {
                    Vec::new()
                } else {
                    s.regions(group)
                };
                let (versioned, _) = s.segment_layout(group, &rows)?;
                require(!versioned || s.versioned, "unexpected segment version")?;
            }
            s.discard_replacement()?;
            s.check_disk(log)?;
        } else {
            require(s.repair.is_empty(), "body repair required")?;
            plan.retained(&s)?;
            j.stable()?;
        }
        c.log = log;
        c.journal = Some(j);
        c.refreshed = false;
        Ok((s, c, plan))
    }
    fn sync_root(&self) -> Result<()> {
        disk_op!(SegmentDir, File::open(&self.policy.root)?.sync_all())?;
        #[cfg(test)]
        journal::interrupt("segments");
        Ok(())
    }
    fn segment(&self, n: u32) -> std::path::PathBuf {
        self.policy.root.join(format!("ledger-{}.bin", n / 256))
    }
    pub fn header(&self, n: u32) -> Result<&Header> {
        Ok(&self.entries.get(&n).ok_or("missing header")?.h)
    }
    pub fn majority_risk(&self) -> Option<xrplite::protocol::MajorityRisk> {
        if self.failed {
            return None;
        }
        self.parent_rules.as_ref().map(|r| r.majority_risk())
    }
    pub fn coverage(&self) -> Result<Option<RangeInclusive<u32>>> {
        require(!self.failed && self.repair.is_empty(), "writer fault")?;
        Ok(self
            .entries
            .first_key_value()
            .map(|(&n, _)| n..=self.through))
    }
    pub fn body(&self, n: u32) -> Result<Body> {
        let e = self.entries.get(&n).ok_or("missing body")?;
        let mut f = OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.segment(n))?;
        let layout = segment::Layout::read(&mut f)?;
        require(
            !layout.versioned() || self.versioned,
            "unexpected segment version",
        )?;
        Self::read_body(&mut f, &layout, e)
    }
    fn read_body(f: &mut File, layout: &segment::Layout, e: &Entry) -> Result<Body> {
        let mut raw = Vec::new();
        layout.load(f, e.h.sequence(), e.offset, e.size, &mut raw)?;
        Self::verify_body(e, &raw)
    }
    fn verify_body(e: &Entry, raw: &[u8]) -> Result<Body> {
        let pairs = Body::decode(raw)?;
        let b = Body::encode(&e.h, &pairs)?;
        require(
            sha2::Sha256::digest(prefixes(&pairs)?.as_flattened())[..] == e.checksum,
            "body index",
        )?;
        Ok(b)
    }
    pub fn checked_body(&mut self, n: u32) -> Result<Body> {
        let result = self.body(n);
        if result.is_err() && self.entries.contains_key(&n) {
            self.repair.insert(n);
        }
        result
    }
    pub fn scrub(&mut self) -> Result<()> {
        if let Some((&n, _)) = self.entries.range(self.cursor..).next() {
            if self.body(n).is_err() {
                self.repair.insert(n);
            }
            self.cursor = n.saturating_add(1);
        } else {
            self.cursor = 0
        }
        Ok(())
    }
    pub fn restore(&mut self, l: &acquire::Ledger) -> Result<()> {
        let n = l.header.sequence();
        let e = self.entries.get(&n).ok_or("missing header")?;
        require(
            self.repair.contains(&n) && l.header.hash() == e.h.hash(),
            "wrong repair",
        )?;
        let b = Body::encode(&e.h, &l.pairs())?;
        require(b.bytes().len() == e.size, "repair size")?;
        Self::verify_body(e, b.bytes())?;
        self.replace_segment(n / 256, self.versioned, Some((n, &b)))?;
        self.body(n)?;
        self.repair.remove(&n);
        Ok(())
    }
    fn write_body(&mut self, l: &acquire::Ledger, out: &mut Vec<u8>) -> Result<()> {
        let b = Body::encode(&l.header, &l.pairs())?;
        self.store_encoded(l, b.bytes(), out, &mut BTreeMap::new())
    }
    fn store_encoded(
        &mut self,
        l: &acquire::Ledger,
        bytes: &[u8],
        out: &mut Vec<u8>,
        staged: &mut BTreeMap<u32, (u64, bool)>,
    ) -> Result<()> {
        let n = l.header.sequence();
        require(!self.entries.contains_key(&n), "duplicate body")?;
        require(
            self.headroom()? > (512 << 20) + segment::HEADER as u64 + bytes.len() as u64,
            "disk reserve",
        )?;
        let mut f = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(self.segment(n))?;
        let meta = f.metadata()?;
        segment::check_file(&meta)?;
        let group = n / 256;
        let offset = self.ends.get(&group).copied().unwrap_or(0);
        let (end, versioned) = if let Some(&cursor) = staged.get(&group) {
            cursor
        } else if offset == 0 {
            (segment::initialize(&mut f, self.versioned)?, self.versioned)
        } else {
            let layout = segment::Layout::read(&mut f)?;
            require(
                !layout.versioned() || self.versioned,
                "unexpected segment version",
            )?;
            let end = layout.end(&self.regions(group))?;
            require(meta.len() >= end, "truncated segment")?;
            (end, layout.versioned())
        };
        let next = segment::write(&mut f, n, end, bytes, versioned, false)?;
        staged.insert(group, (next, versioned));
        disk_op!(BodySync, f.sync_all())?;
        #[cfg(test)]
        journal::interrupt("segment");
        out.extend(l.header.wire_bytes());
        out.extend(offset.to_be_bytes());
        out.extend((u32::try_from(bytes.len())? | (1 << 31)).to_be_bytes());
        out.extend(sha2::Sha256::digest(bytes));
        let ids = prefixes(&l.pairs())?;
        out.extend((ids.len() as u32).to_be_bytes());
        for id in ids {
            out.extend(id);
        }
        self.ends.insert(
            group,
            offset
                .checked_add(bytes.len() as u64)
                .ok_or("invalid location")?,
        );
        Ok(())
    }
    fn read_entry(&self, data: &mut &[u8]) -> Result<Entry> {
        let h = Header::try_from(part(data, 118)?)?;
        let offset = u64::from_be_bytes(part(data, 8)?.try_into()?);
        let word = num(data)?;
        let size = (word & 0x7fff_ffff) as usize;
        require(word >> 31 == 1, "missing journal body digest")?;
        let body_digest = part(data, 32)?.try_into()?;
        require(
            (4..=Body::MAX_BYTES).contains(&size) && offset.checked_add(size as u64).is_some(),
            "invalid location",
        )?;
        Ok(Entry {
            body_digest,
            checksum: [0; 32],
            ids: {
                let count = num(data)? as usize;
                require(count <= 131072, "transaction count")?;
                part(data, 8 * count)?.as_chunks::<8>().0.to_vec()
            },
            support: h.sequence(),
            h,
            offset,
            size,
        })
    }
    fn insert(&mut self, mut e: Entry) -> Result<()> {
        let start = self.replay_index.as_ref().map(|_| Instant::now());
        let n = e.h.sequence();
        require(
            self.transactions + e.ids.len() <= locator::LIMIT
                && self.entries.len() < 1_100_000
                && !self.entries.contains_key(&n),
            "duplicate or full store",
        )?;
        if self.replay_index.is_some() {
            // Each guarded append starts at the previous physical end, even
            // when history is acquired in descending sequence order.
            require(
                e.offset == self.ends.get(&(n / 256)).copied().unwrap_or(0),
                "invalid location",
            )?;
        }
        self.ends.insert(
            n / 256,
            e.offset
                .checked_add(e.size as u64)
                .ok_or("invalid location")?,
        );
        self.transactions += e.ids.len();
        e.checksum = sha2::Sha256::digest(e.ids.as_flattened()).into();
        let full = self.index.insert(n, std::mem::take(&mut e.ids));
        self.hashes.insert(*e.h.hash().as_bytes(), n);
        self.entries.insert(n, e);
        if let (Some(total), Some(start)) = (&mut self.replay_index, start) {
            total.index_time += start.elapsed();
            if full {
                total.ready.insert(n / 256);
            }
        }
        Ok(())
    }
    fn apply(&mut self, c: &Collector, at: u32, mut data: &[u8]) -> Result<()> {
        let count = num(&mut data)? as usize;
        require(
            c.healthy(at) && self.pending.is_none() && (1..=10).contains(&count),
            "inactive authority",
        )?;
        let mut batch = Vec::new();
        let mut latest = None;
        let mut signing_time = self.signing_time;
        let mut previous = None;
        for _ in 0..count {
            let e = self.read_entry(&mut data)?;
            let parent = Header::try_from(part(&mut data, 118)?)?;
            let negative = path(&mut data)?;
            let rules = path(&mut data)?;
            let chain = path(&mut data)?;
            if !chain.is_empty() {
                anchor::check(&parent, &chain)?;
            }
            let p = ParentProofs {
                negative_unl: &acquire::refs(&negative),
                amendments: &acquire::refs(&rules),
            };
            anchor::linked(&parent, &e.h)?;
            let (disabled, rules) = p.registry_and_rules(&parent)?;
            if let Some(old) = latest.as_ref().or(self.parent_rules.as_ref()) {
                require(rules.retains(old), "amendment rollback")?;
            }
            latest = Some(rules);
            let n = e.h.sequence();
            require(
                n > self.through && at.abs_diff(e.h.close_time()) <= 120,
                "stale decision",
            )?;
            if let Some(prev) = batch.last() {
                let prev: &Entry = prev;
                anchor::linked(&prev.h, &e.h)?;
            } else if self.through == 0 || self.through.checked_add(1) != Some(n) {
                require(
                    count == self.policy.rounds && !chain.is_empty(),
                    "anchor required",
                )?;
            } else {
                anchor::linked(self.header(self.through)?, &e.h)?;
            }
            let median = c
                .signing_median(n, e.h.hash(), at, &disabled)
                .ok_or("insufficient votes")?;
            previous = signing_time;
            signing_time = Some((n, median));
            if count > 1 {
                require(
                    c.enabled(n, e.h.hash(), at, &Default::default()).is_some(),
                    "anchor quorum",
                )?;
            }
            batch.push(e);
        }
        require(data.is_empty(), "decision trailer")?;
        let start = batch[0].h.sequence();
        let end = batch[count - 1].h.sequence();
        for e in batch {
            self.insert(e)?;
        }
        self.parent_rules = latest;
        self.previous_signing_time = previous;
        self.signing_time = signing_time;
        if self.through != 0 && start > self.through + 1 {
            self.pending = Some(start);
        } else {
            self.through = end;
        }
        Ok(())
    }
    pub fn commit(&mut self, c: &mut Collector, batch: &[anchor::Candidate]) -> Result<()> {
        self.commit_at(c, batch, now()?)
    }
    fn commit_at(&mut self, c: &mut Collector, batch: &[anchor::Candidate], at: u32) -> Result<()> {
        require(c.tick(at)? && !self.failed, "admission suspended")?;
        let old = self.ends.clone();
        let mut out = (batch.len() as u32).to_be_bytes().to_vec();
        // A segment is not durable until the directory sync succeeds too.
        // Leave coverage closed on any I/O failure in this phase.
        self.failed = true;
        let mut staged = BTreeMap::new();
        let mut seen = std::collections::BTreeSet::new();
        for a in batch {
            require(seen.insert(a.body.header.sequence()), "duplicate body")?;
            let b = Body::encode(&a.body.header, &a.body.pairs())?;
            self.store_encoded(&a.body, b.bytes(), &mut out, &mut staged)?;
            out.extend(a.parent.wire_bytes());
            for nodes in [&a.paths.0, &a.paths.1, &a.chain] {
                add_path(&mut out, nodes);
            }
        }
        self.ends = old;
        self.sync_root()?;
        self.failed = false;
        require(
            self.entries.len() + batch.len() <= 1_100_000
                && self.transactions + batch.iter().map(|a| a.body.rows.len()).sum::<usize>()
                    <= locator::LIMIT,
            "index full",
        )?;
        self.apply(c, at, &out)?;
        if let Err(e) = c.record(7, at, &out) {
            self.failed = true;
            return Err(e);
        }
        Ok(())
    }
}
#[test]
fn empty_restart() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let log = log::Log {
        level: log::Level::Warn,
    };
    let (s, mut c) = Chain::open(p.clone(), log).unwrap();
    assert!(s.coverage().unwrap().is_none());
    c.record(6, now().unwrap(), &[]).unwrap();
    drop(c);
    let (mut s, mut c) = Chain::open(p.clone(), log).unwrap();
    assert!(s.commit(&mut c, &[]).is_err());
    c.record(8, now().unwrap(), &[]).unwrap();
    drop(c);
    assert!(Chain::open(p, log).is_err());
}

impl Chain {
    pub fn target(&self) -> Option<(u32, LedgerHash)> {
        let (&low, e) = self.entries.first_key_value()?;
        let h = if let Some(n) = self.pending {
            self.header(n).ok()?
        } else {
            if self.enough(low) {
                return None;
            }
            &e.h
        };
        (h.sequence() > 1).then(|| (h.sequence() - 1, h.parent_hash()))
    }
    fn enough(&self, low: u32) -> bool {
        let Some(confirmed) = self.through.checked_sub(2) else {
            return false;
        };
        confirmed.saturating_sub(low) >= self.policy.count
            && self
                .header(confirmed)
                .ok()
                .zip(self.header(low).ok())
                .is_some_and(|(a, b)| {
                    a.close_time().saturating_sub(b.close_time()) > self.policy.days * 86400
                })
    }
    fn prepend(&mut self, mut data: &[u8]) -> Result<()> {
        let mut e = self.read_entry(&mut data)?;
        let n = e.h.sequence();
        require(
            data.is_empty() && self.target() == Some((n, e.h.hash())),
            "wrong history target",
        )?;
        let child = self.entries.get(&(n + 1)).ok_or("missing child")?;
        anchor::linked(&e.h, &child.h)?;
        e.support = child.support;
        if self.pending.is_some() {
            if n == self.through + 1 {
                anchor::linked(self.header(self.through)?, &e.h)?;
                self.through = *self.entries.last_key_value().ok_or("missing tip")?.0;
                self.pending = None;
            } else {
                self.pending = Some(n);
            }
        }
        self.insert(e)
    }
    pub fn fill(&mut self, c: &mut Collector, l: &acquire::Ledger) -> Result<()> {
        let n = l.header.sequence();
        require(
            !self.failed && self.target() == Some((n, l.header.hash())),
            "history plan changed",
        )?;
        self.header(n + 1)?
            .check_parent_body(&l.header, &l.pairs())?;
        if self.pending.is_some()
            && n == self.through + 1
            && anchor::linked(self.header(self.through)?, &l.header).is_err()
        {
            self.failed = true;
            c.record(8, now()?, b"fork")?;
            return Err("divergent chain".into());
        }
        self.failed = true;
        let mut out = Vec::new();
        self.write_body(l, &mut out)?;
        self.sync_root()?;
        self.prepend(&out)?;
        c.record(9, now()?, &out)?;
        self.filled += 1;
        self.failed = false;
        Ok(())
    }
    fn retire(&mut self, mut data: &[u8]) -> Result<(u32, Vec<scan::Region>)> {
        let next = num(&mut data)?;
        let first = *self.entries.first_key_value().ok_or("empty store")?.0;
        require(
            data.is_empty()
                && next % 256 == 0
                && first / 256 + 1 == next / 256
                && self.enough(next)
                && self.pending.is_none(),
            "unsafe prune",
        )?;
        let regions = self.regions(first / 256);
        for n in first..next {
            if let Some(e) = self.entries.remove(&n) {
                self.hashes.remove(e.h.hash().as_bytes());
            }
        }
        self.transactions -= self.index.retire(first / 256);
        self.ends.remove(&(first / 256)).ok_or("invalid location")?;
        if let Some(progress) = &mut self.replay_index {
            progress.retire(first / 256);
        }
        Ok((first / 256, regions))
    }
    pub fn prune(&mut self, c: &mut Collector) -> Result<()> {
        require(!self.failed, "writer fault")?;
        if self.pending.is_some() {
            return Ok(());
        }
        if let Some((&low, _)) = self.entries.first_key_value()
            && let Some(next) = (low / 256 + 1).checked_mul(256)
            && self.enough(next)
        {
            let raw = next.to_be_bytes();
            self.failed = true;
            self.retire(&raw)?;
            c.record(10, now()?, &raw)?;
            #[cfg(test)]
            journal::interrupt("retirement");
            disk_op!(Prune, std::fs::remove_file(self.segment(low)))?;
            #[cfg(test)]
            journal::interrupt("retired_unlink");
            self.sync_root()?;
            self.failed = false;
        }
        Ok(())
    }
}
#[test]
fn count_and_boundary() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 1,
        days: 1,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let (mut s, _) = Chain::open(
        p,
        log::Log {
            level: log::Level::Warn,
        },
    )
    .unwrap();
    let h = Header::try_from(&include_bytes!("../../../tests/fixtures/109037289.bin")[..]).unwrap();
    s.through = h.sequence();
    let hash = h.parent_hash();
    s.insert(Entry {
        body_digest: [0; 32],
        checksum: [0; 32],
        ids: vec![],
        support: s.through,
        h,
        offset: 0,
        size: 4,
    })
    .unwrap();
    assert_eq!(s.target(), Some((109037288, hash)));
    assert!(s.retire(&109037312u32.to_be_bytes()).is_err());
    assert!(s.prepend(&[0; 130]).is_err());
}

fn prefixes(rows: &[(&[u8], &[u8])]) -> Result<Vec<[u8; 8]>> {
    let mut ids = Vec::with_capacity(rows.len());
    for (raw, _) in rows {
        ids.push(xrplite::TransactionId::compute(raw)?.as_bytes()[..8].try_into()?);
    }
    ids.sort_unstable();
    Ok(ids)
}
impl Chain {
    pub fn support(&self, n: u32) -> Result<u32> {
        Ok(self.entries.get(&n).ok_or("missing header")?.support)
    }
    pub fn ledger_sequence(&self, h: LedgerHash) -> Result<Option<u32>> {
        Ok(self.hashes.get(h.as_bytes()).copied())
    }
    pub fn transaction_candidates(
        &self,
        id: &[u8; 32],
        scan: RangeInclusive<u32>,
    ) -> Result<Vec<u32>> {
        require(
            !scan.is_empty() && *scan.end() <= self.through,
            "unavailable",
        )?;
        self.index.find(id, scan)
    }
    pub fn check_disk(&mut self, log: log::Log) -> Result<()> {
        let next = self
            .pressure
            .update(self.headroom()?, journal::space(&self.policy.guard)?);
        if next != self.pressure {
            log.event(
                if next == Pressure::Normal {
                    log::Level::Info
                } else {
                    log::Level::Warn
                },
                "Storage",
                format_args!("{}", next.explain()),
            );
            self.pressure = next;
        }
        Ok(())
    }
    pub fn can_fill(&self) -> bool {
        self.pressure == Pressure::Normal
            || (self.pending.is_some() && self.pressure == Pressure::HistoryPaused)
    }
    pub fn headroom(&self) -> Result<u64> {
        journal::space(&self.policy.root)
    }
}

#[cfg(test)]
fn public_body() -> acquire::Ledger {
    fixture_body(include_str!("../../../tests/fixtures/109037289.txt"))
}
#[cfg(test)]
fn fixture_body(text: &str) -> acquire::Ledger {
    let mut lines = text.lines();
    let header = input::decode(lines.next().unwrap().split_whitespace().next().unwrap()).unwrap();
    acquire::Ledger {
        header: Header::try_from(header.as_slice()).unwrap(),
        rows: lines
            .map(|l| {
                let mut pair = l.split_whitespace();
                (
                    input::decode(pair.next().unwrap()).unwrap(),
                    input::decode(pair.next().unwrap()).unwrap(),
                )
            })
            .collect(),
    }
}

#[test]
fn interrupted_publication() {
    use std::{env, process::Command};
    let _trial = journal::CRASH_TRIAL.lock().unwrap();
    let log = log::Log {
        level: log::Level::Warn,
    };
    let policy = |root, guard| policy::Policy {
        root,
        guard,
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    if let Some(root) = env::var_os("XRPLITE_TEST_STORE") {
        let (mut s, mut c) = Chain::open(
            policy(
                root.into(),
                env::var_os("XRPLITE_TEST_GUARD").unwrap().into(),
            ),
            log,
        )
        .unwrap();
        s.write_body(&public_body(), &mut Vec::new()).unwrap();
        s.sync_root().unwrap();
        // Exercise the real append ordering with a clock event. No fabricated quorum.
        c.record(6, now().unwrap(), &[]).unwrap();
        panic!("missed interruption");
    }
    for stage in [
        "segment_header",
        "body",
        "segment_slot",
        "segment",
        "segments",
        "frame",
        "payload",
        "journal",
        "pending",
        "head",
        "rename",
        "directory",
    ] {
        let d = crate::support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        drop(Chain::open(p.clone(), log).unwrap());
        let child = Command::new(env::current_exe().unwrap())
            .args(["--exact", "storage::chain::interrupted_publication"])
            .env("XRPLITE_TEST_STORE", &p.root)
            .env("XRPLITE_TEST_GUARD", &p.guard)
            .env("XRPLITE_TEST_INTERRUPT", stage)
            .output()
            .unwrap();
        assert_eq!(child.status.code(), Some(97), "{stage} {:?}", child);
        let (s, c) = Chain::open(p, log).unwrap();
        assert!(s.coverage().unwrap().is_none());
        assert_eq!(c.last_event > 0, matches!(stage, "rename" | "directory"));
    }
}
#[test]
fn corrupted_body_blocks_coverage_until_verified_repair() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let (mut s, _c) = Chain::open(
        p,
        log::Log {
            level: log::Level::Warn,
        },
    )
    .unwrap();
    let mut l = public_body();
    let n = l.header.sequence();
    let mut bytes = Vec::new();
    s.write_body(&l, &mut bytes).unwrap();
    s.insert(s.read_entry(&mut bytes.as_slice()).unwrap())
        .unwrap();
    s.through = n;
    s.verify_retained(log::Log {
        level: log::Level::Warn,
    })
    .unwrap();
    assert!(s.repair.is_empty());
    assert_eq!(
        s.entries[&n].body_digest[..],
        sha2::Sha256::digest(s.body(n).unwrap().bytes())[..]
    );
    assert!(s.read_entry(&mut &bytes[..161]).is_err());
    let mut legacy = bytes.clone();
    legacy[126] &= 0x7f;
    legacy.drain(130..162);
    assert!(matches!(s.read_entry(&mut legacy.as_slice()),
        Err(e) if e.to_string() == "missing journal body digest"));
    let mut file = OpenOptions::new().write(true).open(s.segment(n)).unwrap();
    file.write_all(&[255; 8]).unwrap();
    s.verify_retained(log::Log {
        level: log::Level::Warn,
    })
    .unwrap();
    assert!(s.repair.contains(&n));
    s.repair.clear();
    assert!(s.checked_body(n).is_err());
    assert!(s.coverage().is_err());
    s.repair.clear();
    s.scrub().unwrap();
    assert!(s.coverage().is_err());
    l.rows[0].1[0] ^= 1;
    assert!(s.restore(&l).is_err());
    assert!(s.coverage().is_err());
    // Never write through a hard link during repair, even after a short read.
    file.set_len(1).unwrap();
    let alias = d.0.join("hardlink");
    std::fs::hard_link(s.segment(n), &alias).unwrap();
    assert!(s.restore(&public_body()).is_err());
    assert_eq!(std::fs::read(&alias).unwrap(), vec![255]);
    assert!(s.coverage().is_err());
    std::fs::remove_file(alias).unwrap();
    s.restore(&public_body()).unwrap();
    assert_eq!(s.coverage().unwrap(), Some(n..=n));
    assert_eq!(file.metadata().unwrap().len(), 1);
    OpenOptions::new()
        .write(true)
        .open(s.segment(n))
        .unwrap()
        .set_len(1)
        .unwrap();
    s.verify_retained(log::Log {
        level: log::Level::Warn,
    })
    .unwrap();
    assert!(s.coverage().is_err());
    // A peer may supply the same committed set in another traversal order.
    let mut reordered = public_body();
    reordered.rows.reverse();
    s.restore(&reordered).unwrap();
    s.verify_retained(log::Log {
        level: log::Level::Warn,
    })
    .unwrap();
    assert_eq!(s.coverage().unwrap(), Some(n..=n));
}

// A synthetic index workload only. No fabricated bodies or trust observations.
#[test]
#[ignore = "full retention window, several hundred MiB"]
fn retention_index_window() {
    const FIRST: u32 = 100_000_000;
    const LOW: u32 = FIRST + 256;
    const LAST: u32 = LOW + 360_002;
    let d = crate::support::Paths::new();
    let policy = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let (mut s, _collector) = Chain::open(
        policy,
        log::Log {
            level: log::Level::Warn,
        },
    )
    .unwrap();
    let key = |n: u32, i: u64| {
        (u64::from(n) * 100 + i)
            .wrapping_mul(0x9e3779b97f4a7c15)
            .to_be_bytes()
    };
    let start = Instant::now();
    for n in (FIRST..=LAST).rev() {
        let mut raw = [0u8; 118];
        raw[..4].copy_from_slice(&n.to_be_bytes());
        raw[112..116].copy_from_slice(&(4 * n).to_be_bytes());
        let mut ids: Vec<_> = (0..100).map(|i| key(n, i)).collect();
        ids.sort_unstable();
        s.insert(Entry {
            h: Header::try_from(raw.as_slice()).unwrap(),
            offset: 0,
            size: 4,
            support: LAST,
            ids,
            checksum: [0; 32],
            body_digest: [0; 32],
        })
        .unwrap();
    }
    let built = start.elapsed();
    s.through = LAST - 1;
    assert!(s.retire(&LOW.to_be_bytes()).is_err());
    s.through = LAST;
    assert!(s.target().is_none());
    assert_eq!(s.transactions, 36_025_900);
    s.retire(&LOW.to_be_bytes()).unwrap();
    assert_eq!(s.transactions, 36_000_300);
    assert_eq!(s.coverage().unwrap(), Some(LOW..=LAST));
    let search = Instant::now();
    for n in [FIRST, LOW, LAST]
        .into_iter()
        .chain((LOW..=LAST).step_by(3600))
    {
        let mut id = [0; 32];
        id[..8].copy_from_slice(&key(n, 77));
        let hits = s.index.find(&id, FIRST..=LAST).unwrap();
        if n == FIRST {
            assert!(hits.is_empty())
        } else {
            assert_eq!(hits, [n])
        }
    }
    eprintln!("Build {built:?}, 104 lookups {:?}", search.elapsed());
}

#[cfg(test)]
pub fn rpc_fixture(dir: &support::Paths) -> (Chain, Collector) {
    use serde_json::Value;
    use support::bytes;
    use xrplite::evidence::SignedList;
    let p = policy::Policy {
        root: dir.0.clone(),
        guard: dir.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let (mut st, mut c) = Chain::open(
        p,
        log::Log {
            level: log::Level::Warn,
        },
    )
    .unwrap();
    let f = support::rpc_data();
    let pin = f["publisher"].as_str().unwrap().parse().unwrap();
    c.history = History::new(&[pin], 850776900, 850778100).unwrap();
    c.history
        .apply(
            &SignedList::verify(&serde_json::to_vec(&f["listing"]).unwrap(), pin).unwrap()[0],
            850777000,
        )
        .unwrap();
    c.refreshed_at(850777400).unwrap();
    for addr in ["1.1.1.1:51235", "8.8.8.8:51235"] {
        c.peers.seen(addr.parse().unwrap());
    }
    for row in f["headers"].as_array().unwrap() {
        let header = Header::try_from(bytes(&row["header"]).as_slice()).unwrap();
        let i = header.sequence();
        let rows = if i == 43 {
            include_str!("../../../tests/fixtures/109037289.txt")
                .lines()
                .rev()
                .take(83)
                .map(|line| {
                    let mut it = line.split_whitespace();
                    (
                        bytes(&Value::from(it.next().unwrap())),
                        bytes(&Value::from(it.next().unwrap())),
                    )
                })
                .collect::<Vec<_>>()
        } else {
            row["raw"]
                .as_array()
                .unwrap()
                .iter()
                .map(|r| (bytes(&r["tx_blob"]), bytes(&r["meta_blob"])))
                .collect()
        };

        let l = acquire::Ledger { header, rows };
        let mut raw = Vec::new();
        st.write_body(&l, &mut raw).unwrap();
        st.insert(st.read_entry(&mut raw.as_slice()).unwrap())
            .unwrap();
        st.through = i;
    }
    (st, c)
}

// Isolate durable storage cost on the test filesystem without generating votes,
// staging a synthetic anchor or making any of the repeated bodies publishable.
#[test]
#[ignore = "128 synced body and guard writes to a disposable store"]
fn durable_body_cost() {
    let d = crate::support::Paths::new();
    let p = policy::Policy {
        root: d.0.clone(),
        guard: d.1.clone(),
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    };
    let log = log::Log {
        level: log::Level::Warn,
    };
    let (mut st, mut c) = Chain::open(p.clone(), log).unwrap();
    let mut body = public_body();
    assert!(st.can_fill());
    let start = Instant::now();
    for i in 256..384u32 {
        let mut h = *body.header.wire_bytes();
        h[..4].copy_from_slice(&i.to_be_bytes());
        body.header = Header::try_from(h.as_slice()).unwrap();
        let mut entry = Vec::new();
        st.write_body(&body, &mut entry).unwrap();
        st.insert(st.read_entry(&mut entry.as_slice()).unwrap())
            .unwrap();
        st.sync_root().unwrap();
        // As in interrupted_publication, sync a real clock event instead of a
        // decision. Journal payloads here are smaller than history decisions.
        c.record(6, now().unwrap(), &[]).unwrap();
    }
    let elapsed = start.elapsed().as_secs_f64();
    eprintln!(
        "128 durable samples in {elapsed:.3}s, {:.2} samples/s, {} transactions per body",
        128. / elapsed,
        body.rows.len()
    );
    drop((st, c));
    let (st, _) = Chain::open(p, log).unwrap();
    assert!(st.coverage().unwrap().is_none());
}

// Local capacity experiment only. The synthetic child is deliberately absent
// from the journal. Reopening this disposable store must fail closed.
#[test]
#[ignore = "256 ordered, synced historical writes and an independent read pass"]
fn history_pipeline_cost() {
    const LOW: u32 = 256;
    const HIGH: u32 = 512;
    let dir = support::Paths::new();
    let policy = policy::Policy {
        root: dir.0.clone(),
        guard: dir.1.clone(),
        count: 360000,
        days: 15,
        floor: 21,
        rounds: 2,
        freshness: 900,
    };
    let log = log::Log {
        level: log::Level::Warn,
    };
    let (mut st, mut collector) = Chain::open(policy.clone(), log).unwrap();
    assert!(st.can_fill());
    let fixtures = [
        public_body(),
        fixture_body(include_str!("../../../tests/fixtures/109053423.txt")),
    ];
    let frames = fixtures
        .each_ref()
        .map(|l| Body::encode(&l.header, &l.pairs()).unwrap());
    let mut headers = Vec::new();
    let mut parent = [0; 32];
    for n in LOW..=HIGH {
        let mut raw = *fixtures[n as usize % 2].header.wire_bytes();
        raw[..4].copy_from_slice(&n.to_be_bytes());
        raw[12..44].copy_from_slice(&parent);
        raw[108..112].copy_from_slice(&(n * 4 - 4).to_be_bytes());
        raw[112..116].copy_from_slice(&(n * 4).to_be_bytes());
        let h = Header::try_from(raw.as_slice()).unwrap();
        parent = *h.hash().as_bytes();
        headers.push(h);
    }
    let tip = acquire::Ledger {
        header: headers.pop().unwrap(),
        rows: fixtures[0].rows.clone(),
    };
    let mut raw = Vec::new();
    st.write_body(&tip, &mut raw).unwrap();
    st.sync_root().unwrap();
    st.insert(st.read_entry(&mut raw.as_slice()).unwrap())
        .unwrap();
    st.through = HIGH;
    let mut times = Vec::new();
    let mut bytes = 0;
    let started = Instant::now();
    for h in headers.into_iter().rev() {
        let start = Instant::now();
        let frame = frames[h.sequence() as usize % 2].bytes();
        bytes += frame.len();
        let rows = Body::decode(frame)
            .unwrap()
            .into_iter()
            .map(|(a, b)| (a.to_vec(), b.to_vec()))
            .collect();
        let body = acquire::Ledger { header: h, rows };
        st.fill(&mut collector, &body).unwrap();
        times.push(start.elapsed());
    }
    let write = started.elapsed().as_secs_f64();
    assert_eq!(st.filled, u64::from(HIGH - LOW));
    let started = Instant::now();
    for n in LOW..HIGH {
        assert_eq!(
            st.checked_body(n).unwrap().bytes(),
            frames[n as usize % 2].bytes()
        );
        assert_eq!(st.support(n).unwrap(), HIGH);
        assert_eq!(
            st.ledger_sequence(st.header(n).unwrap().hash()).unwrap(),
            Some(n)
        );
    }
    let read = started.elapsed().as_secs_f64();
    times.sort_unstable();
    let count = times.len() as f64;
    eprintln!(
        "Ordered fill {count} bodies, {bytes} logical bytes, {:.2}/s, p50 {:?}, p95 {:?}, max {:?}. Separate verified readback {:.2}/s",
        count / write,
        times[127],
        times[243],
        times[255],
        count / read
    );
    drop((st, collector));
    assert!(matches!(Chain::open(policy, log), Err(e) if e.to_string() == "wrong history target"));
}

#[test]
#[ignore = "run through tools/check_xrph.py with independent multi-page segments"]
fn xrph_durable_rates() {
    let root = std::env::var("XRPH_FIXTURES").unwrap();
    let raw = std::fs::read(Path::new(&root).join("window")).unwrap();
    for rate in [2u32, 5, 10] {
        let dir = support::Paths::new();
        let policy = policy::Policy {
            root: dir.0.clone(),
            guard: dir.1.clone(),
            count: 360000,
            days: 15,
            floor: 21,
            rounds: 2,
            freshness: 900,
        };
        let log = log::Log {
            level: log::Level::Warn,
        };
        let (mut st, mut collector) = Chain::open(policy.clone(), log).unwrap();
        let started = Instant::now();
        let mut bodies = network::xrpla::sample_segment(&raw).unwrap();
        let decode = started.elapsed();
        let tip = bodies.pop().unwrap();
        let mut entry = vec![];
        st.write_body(&tip, &mut entry).unwrap();
        st.sync_root().unwrap();
        st.insert(st.read_entry(&mut entry.as_slice()).unwrap())
            .unwrap();
        st.through = tip.header.sequence();
        let mut times = vec![];
        let first = Instant::now();
        for i in 0..rate * 10 {
            let t = Instant::now();
            let l = bodies.pop().unwrap();
            assert_eq!(st.target(), Some((l.header.sequence(), l.header.hash())));
            st.fill(&mut collector, &l).unwrap();
            times.push(t.elapsed());
            let interval = Duration::from_secs(1) / rate;
            std::thread::sleep(interval.saturating_sub(t.elapsed()));
            assert_eq!(st.filled, u64::from(i + 1));
        }
        let elapsed = first.elapsed();
        let total = started.elapsed();
        times.sort_unstable();
        for seq in 356 - rate * 10..356 {
            let body = st.checked_body(seq).unwrap();
            let reference = if seq % 2 == 0 {
                public_body()
            } else {
                fixture_body(include_str!("../../../tests/fixtures/109053423.txt"))
            };
            assert_eq!(
                body.bytes(),
                Body::encode(&reference.header, &reference.pairs())
                    .unwrap()
                    .bytes()
            );
            assert_eq!(
                st.ledger_sequence(st.header(seq).unwrap().hash()).unwrap(),
                Some(seq)
            );
            assert_eq!(st.support(seq).unwrap(), 356);
        }
        eprintln!(
            "XRPH {rate}/s target, {} bytes, {:?} decode, {} durable fills, {:.3}/s paced, {:.3}/s including decode and setup, p95 {:?}",
            raw.len(),
            decode,
            st.filled,
            st.filled as f64 / elapsed.as_secs_f64(),
            st.filled as f64 / total.as_secs_f64(),
            times[(times.len() * 95).div_ceil(100) - 1]
        );
        drop((st, collector));
        assert!(
            Chain::open(policy, log).is_err(),
            "synthetic anchor must fail replay"
        );
    }
}

#[test]
#[ignore = "signed local source through tools/check_xrph.py"]
fn xrph_automatic_archive() {
    use network::xrpla::{Provider, Step};
    use std::sync::atomic::Ordering::Relaxed;
    let root = std::path::PathBuf::from(std::env::var("XRPH_FIXTURES").unwrap());
    let raw = std::fs::read(root.join("window")).unwrap();
    let mut reference = network::xrpla::sample_segment(&raw).unwrap();
    let dir = support::Paths::new();
    let policy = policy::Policy {
        root: dir.0.clone(),
        guard: dir.1.clone(),
        count: 360000,
        days: 15,
        floor: 21,
        rounds: 2,
        freshness: 900,
    };
    let log = log::Log {
        level: log::Level::Warn,
    };
    let (mut st, mut c) = Chain::open(policy.clone(), log).unwrap();
    let tip = reference.pop().unwrap();
    let mut entry = vec![];
    st.write_body(&tip, &mut entry).unwrap();
    st.sync_root().unwrap();
    st.insert(st.read_entry(&mut entry.as_slice()).unwrap())
        .unwrap();
    st.through = tip.header.sequence();
    let stats = telemetry::acquisition::Acquisition::default();
    let mut provider = Provider::synthetic(dir.0.clone(), &root);
    let started = Instant::now();
    let mut commits = Vec::new();
    let mut prefetched = false;
    while st.filled < 100 {
        assert!(started.elapsed() < Duration::from_secs(60));
        let (n, hash) = st.target().unwrap();
        let step = provider.step(n, hash, &stats, || true);
        if n >= 286 && stats.archive_starts.load(Relaxed) == 6 {
            prefetched = true;
        }
        match step {
            Step::Ready(l) => {
                assert_eq!(l.header.hash(), reference.pop().unwrap().header.hash());
                let t = Instant::now();
                st.fill(&mut c, &l).unwrap();
                commits.push(t.elapsed());
                stats.archive_commits.fetch_add(1, Relaxed);
            }
            Step::Wait(ms) => std::thread::sleep(Duration::from_millis(ms)),
            Step::Fallback => panic!("fixture archive failed"),
        }
    }
    let total = started.elapsed();
    commits.sort_unstable();
    assert_eq!(stats.archive_starts.load(Relaxed), 6);
    assert_eq!(stats.source_failures.load(Relaxed), 0);
    assert!(total >= Duration::from_secs(5));
    for seq in 256..356 {
        st.checked_body(seq).unwrap();
        assert_eq!(st.support(seq).unwrap(), 356);
    }
    eprintln!(
        "Automatic archive, 100 synced fills in {total:?}, {:.3}/s, p95 {:?}, {} bytes, prefetch {prefetched}",
        100. / total.as_secs_f64(),
        commits[94],
        stats.archive_bytes.load(Relaxed)
    );
    drop((st, c, provider));
    assert!(
        Chain::open(policy, log).is_err(),
        "synthetic anchor must fail replay"
    );
}
