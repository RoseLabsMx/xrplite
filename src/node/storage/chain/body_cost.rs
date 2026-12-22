//! Disposable storage benchmark only. Tag zero is never accepted by node
//! replay. No compressed entry is written to the input or to a usable store.
use super::*;
use rustix::time::{ClockId, clock_gettime};
use serde_json::json;
use std::{borrow::Cow, fs, os::unix::fs::MetadataExt, path::PathBuf};

const LOG: log::Log = log::Log {
    level: log::Level::Fatal,
};
const LIMIT: usize = 192;
const BUDGET: usize = 96 << 20;

#[derive(Clone, Copy, Debug, PartialEq)]
enum Codec {
    Raw,
    V1,
    Lz4,
    Zstd(i32),
}
const CODECS: [Codec; 4] = [Codec::Raw, Codec::Lz4, Codec::Zstd(1), Codec::Zstd(3)];

impl Codec {
    fn pack(self, raw: &[u8]) -> Result<Cow<'_, [u8]>> {
        let packed = match self {
            Self::Raw | Self::V1 => return Ok(Cow::Borrowed(raw)),
            Self::Lz4 => lz4_flex::block::compress(raw),
            Self::Zstd(level) => zstd::bulk::compress(raw, level)?,
        };
        // Include the four bytes of extra guarded metadata in the decision.
        if packed.len() + 4 >= raw.len() {
            return Ok(Cow::Borrowed(raw));
        }
        // The startup fast path hashes stored bytes. Establish losslessness
        // before computing that digest, even for locally compressed output.
        require(self.unpack(&packed, raw.len())? == raw, "codec round trip")?;
        Ok(Cow::Owned(packed))
    }

    fn unpack(self, stored: &[u8], len: usize) -> Result<Vec<u8>> {
        require(
            (4..=Body::MAX_BYTES).contains(&len) && stored.len() < len,
            "codec length",
        )?;
        if matches!(self, Self::Zstd(_)) {
            return segment::decompress(stored, len);
        }
        require(self == Self::Lz4, "unexpected compression")?;
        let mut raw = vec![0; len];
        let decoded = lz4_flex::block::decompress_into(stored, &mut raw)?;
        require(decoded == len, "codec output")?;
        Ok(raw)
    }
}

fn policy(root: PathBuf, guard: PathBuf) -> policy::Policy {
    policy::Policy {
        root,
        guard,
        count: 360000,
        days: 15,
        freshness: 900,
        floor: 21,
        rounds: 2,
    }
}

// Load only a stopped, verified observer trial. No RPC, acquisition or
// modification of the input. Cap both the number of bodies and total bytes.
fn sample() -> Result<Vec<acquire::Ledger>> {
    if let Some(root) = std::env::var_os("XRPLITE_COST_STORE") {
        let db = PathBuf::from(root);
        let p = policy(db.clone(), db.join("guard"));
        let (s, c, _) = Chain::recover(p, LOG, journal::Mode::Verify)?;
        let mut budget = BUDGET;
        let mut sample = vec![];
        for n in s.coverage()?.ok_or("empty trial")?.rev().take(LIMIT) {
            let e = &s.entries[&n];
            let Some(left) = budget.checked_sub(e.size) else {
                break;
            };
            budget = left;
            let b = s.body(n)?;
            sample.push(acquire::Ledger {
                header: Header::try_from(e.h.wire_bytes().as_slice())?,
                rows: b
                    .pairs()?
                    .into_iter()
                    .map(|(t, m)| (t.to_vec(), m.to_vec()))
                    .collect(),
            });
        }
        c.journal.as_ref().ok_or("missing journal")?.stable()?;
        require(sample.len() >= 16, "too few retained samples")?;
        return Ok(sample);
    }
    let fixtures = [
        public_body(),
        fixture_body(include_str!("../../../../tests/fixtures/109053423.txt")),
    ];
    (0..128u32)
        .map(|i| {
            let l = &fixtures[(i % 2) as usize];
            let mut h = *l.header.wire_bytes();
            h[..4].copy_from_slice(&(256 + i).to_be_bytes());
            Ok(acquire::Ledger {
                header: Header::try_from(h.as_slice())?,
                rows: l.rows.clone(),
            })
        })
        .collect()
}

fn cpu() -> Duration {
    let t = clock_gettime(ClockId::ProcessCPUTime);
    Duration::new(t.tv_sec as u64, t.tv_nsec as u32)
}

#[derive(Default)]
struct Phase {
    wall: Duration,
    cpu: Duration,
    times: Vec<Duration>,
}
impl Phase {
    fn measure(&mut self, f: impl FnOnce(&mut Vec<Duration>) -> Result<()>) -> Result<()> {
        let used = cpu();
        let start = Instant::now();
        f(&mut self.times)?;
        self.wall += start.elapsed();
        self.cpu += cpu() - used;
        Ok(())
    }
    fn summary(&mut self) -> serde_json::Value {
        self.times.sort_unstable();
        let n = self.times.len();
        json!({"samples":n, "wall_us": self.wall.as_micros(), "cpu_us": self.cpu.as_micros(),
            "p50_us": self.times[n.div_ceil(2)-1].as_micros(), "p95_us":self.times[(95*n).div_ceil(100)-1].as_micros()})
    }
}

#[derive(Default)]
struct Cost {
    writes: Phase,
    reads: Phase,
    restart: Phase,
    sizes: Option<serde_json::Value>,
}

// Deterministic Fisher-Yates permutation. Each codec sees the same sequence
// within a round. Each body gets a fresh open and seek.
fn shuffled(n: usize, round: usize) -> Vec<usize> {
    let mut indices: Vec<_> = (0..n).collect();
    let mut seed = 17 + round as u64;
    for i in (1..n).rev() {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        indices.swap(i, (seed >> 32) as usize % (i + 1));
    }
    indices
}

fn verified_read(s: &Chain, n: u32, codec: Codec, len: Option<usize>) -> Result<Body> {
    let Some(len) = len else { return s.body(n) };
    let e = &s.entries[&n];
    let mut file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(s.segment(n))?;
    file.seek(SeekFrom::Start(e.offset))?;
    let mut bytes = vec![0; e.size];
    file.read_exact(&mut bytes)?;
    require(
        sha2::Sha256::digest(&bytes)[..] == e.body_digest,
        "stored digest",
    )?;
    let raw = codec.unpack(&bytes, len)?;
    let pairs = Body::decode(&raw)?;
    let body = Body::encode(&e.h, &pairs)?;
    require(
        sha2::Sha256::digest(prefixes(&pairs)?.as_flattened())[..] == e.checksum,
        "body index",
    )?;
    Ok(body)
}

impl Cost {
    fn trial(&mut self, input: &[acquire::Ledger], codec: Codec, round: usize) -> Result<()> {
        let d = support::Paths::new();
        let p = policy(d.0.clone(), d.1.clone());
        let (mut s, mut c) = Chain::open(p.clone(), LOG)?;
        s.versioned = codec == Codec::V1;
        let mut j = c.journal.take().ok_or("missing journal")?;
        let mut logical = 0;
        let mut staged = BTreeMap::new();
        self.writes.measure(|times| {
            for l in input {
                let start = Instant::now();
                let body = Body::encode(&l.header, &l.pairs())?;
                let raw = body.bytes();
                logical += raw.len();
                let bytes = codec.pack(raw)?;
                let mut event = vec![0; 5];
                if matches!(codec, Codec::Raw | Codec::V1) {
                    staged.clear();
                }
                s.store_encoded(l, &bytes, &mut event, &mut staged)?;
                s.sync_root()?;
                let mut data = &event[5..];
                s.insert(s.read_entry(&mut data)?)?;
                require(data.is_empty(), "index trailer")?;
                if bytes.len() < raw.len() {
                    event.extend(u32::try_from(raw.len())?.to_be_bytes());
                }
                j.append(&event)?;
                times.push(start.elapsed());
            }
            Ok(())
        })?;
        let mut files = 0;
        let mut allocated = 0;
        let mut compressed = 0;
        for &segment in s.ends.keys() {
            let m = fs::metadata(s.segment(segment * 256))?;
            if s.versioned {
                let mut file = File::open(s.segment(segment * 256))?;
                let layout = segment::Layout::read(&mut file)?;
                for row in s.regions(segment) {
                    compressed +=
                        usize::from(layout.span(row.n, row.offset, row.size)?.1 < row.size);
                }
            }
            files += m.len();
            allocated += m.blocks() * 512;
        }
        let journal_bytes = j.disk;
        drop(j);
        let mut lengths = BTreeMap::new();
        // Repeat a warm restart, including guarded replay, locator rebuild
        // and the normal stored-digest scan. No votes or authority events.
        for _ in 0..3 {
            s.entries.clear();
            s.ends.clear();
            s.hashes.clear();
            s.transactions = 0;
            s.index = locator::Index::default();
            s.replay_index = Some(scan::Progress::default());
            lengths.clear();
            let mut held = None;
            self.restart.measure(|times| {
                let start = Instant::now();
                held = Some(journal::Journal::open(&p, |mut event| {
                    require(part(&mut event, 5)? == [0; 5], "benchmark event")?;
                    let entry = s.read_entry(&mut event)?;
                    if !event.is_empty() {
                        let len = num(&mut event)? as usize;
                        require(
                            event.is_empty() && len <= Body::MAX_BYTES && entry.size + 4 < len,
                            "codec size",
                        )?;
                        lengths.insert(entry.h.sequence(), len);
                    }
                    s.insert(entry)
                })?);
                s.replay_index.take();
                s.verify_retained(LOG)?;
                require(
                    s.repair.is_empty() && s.entries.len() == input.len(),
                    "incomplete scan",
                )?;
                times.push(start.elapsed());
                Ok(())
            })?;
            let j = held.ok_or("missing journal")?;
            let order = shuffled(input.len(), round);
            self.reads.measure(|times| {
                for &i in &order {
                    let l = &input[i];
                    let n = l.header.sequence();
                    let start = Instant::now();
                    let b = verified_read(&s, n, codec, lengths.get(&n).copied())?;
                    times.push(start.elapsed());
                    require(b.pairs()? == l.pairs(), "different transaction or metadata")?;
                }
                Ok(())
            })?;
            j.stable()?;
        }
        let sizes = json!({"bodies":input.len(),"compressed":compressed + lengths.len(),"raw_bytes":logical,
            "segment_bytes":files,"segment_allocated":allocated,"journal_bytes":journal_bytes});
        if let Some(old) = &self.sizes {
            for key in ["raw_bytes", "segment_bytes", "journal_bytes", "compressed"] {
                require(sizes[key] == old[key], "inconsistent size")?;
            }
        }
        self.sizes = Some(sizes);
        require(
            matches!(Chain::open(p, LOG), Err(e) if e.to_string() == "unknown event"),
            "benchmark journal accepted",
        )
    }
}

#[test]
#[ignore = "rotating synced per-body codec comparison on disposable stores"]
fn body_storage_cost() -> Result<()> {
    compare(CODECS, 4)
}

#[test]
#[ignore = "raw and v1 physical storage with identical logical journal entries"]
fn versioned_body_cost() -> Result<()> {
    compare([Codec::Raw, Codec::V1], 4)
}

fn compare<const N: usize>(codecs: [Codec; N], rounds: usize) -> Result<()> {
    let input = sample()?;
    let mut costs = codecs.map(|_| Cost::default());
    for round in 0..rounds {
        for i in 0..N {
            let k = (round + i) % N;
            costs[k].trial(&input, codecs[k], round)?;
        }
    }
    for (codec, mut cost) in codecs.into_iter().zip(costs) {
        eprintln!(
            "{}",
            json!({"codec":format!("{codec:?}"),"sizes":cost.sizes,
            "writes":cost.writes.summary(),"reads":cost.reads.summary(),"restart":cost.restart.summary()})
        );
    }
    Ok(())
}

#[test]
fn codec_bounds_and_exact_round_trip() -> Result<()> {
    let l = public_body();
    let b = Body::encode(&l.header, &l.pairs())?;
    for codec in CODECS {
        let empty = [0; 4];
        assert!(matches!(codec.pack(&empty)?, Cow::Borrowed(_)));
        let raw = b.bytes();
        let packed = codec.pack(raw)?;
        if codec == Codec::Raw {
            assert_eq!(packed.as_ref(), raw);
            continue;
        }
        assert!(packed.len() < raw.len());
        assert_eq!(codec.unpack(&packed, raw.len())?, raw);
        assert!(codec.unpack(&packed, Body::MAX_BYTES + 1).is_err());
        assert!(codec.unpack(&packed, raw.len() - 1).is_err());
        assert!(
            codec
                .unpack(&packed[..packed.len() / 2], raw.len())
                .is_err()
        );
    }
    Ok(())
}
