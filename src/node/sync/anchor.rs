//! A fingerprint in authenticated LedgerHashes binds the selected network.
//! It confers no authority over a later ledger by itself.
use crate::*;
use xrplite::{LedgerHash, RawLedgerHeader, protocol::Object, quorum::compare_state_path};
pub(crate) const HEIGHT: u32 = 109_037_056;
const MAIN: &str = "B1FA1E7F9BB89B44404117BF9F67D09A66872EE40909053F1BF0885819A39C74";
fn key() -> [u8; 32] {
    let mut out = [0; 32];
    out.copy_from_slice(
        &Sha512::new()
            .chain_update(b"\0s")
            .chain_update((HEIGHT >> 16).to_be_bytes())
            .finalize()[..32],
    );
    out
}
fn entry(raw: &[u8], n: u32) -> Result<()> {
    let o = Object::decode(raw)?;
    require(o.entry_type()? == "LedgerHashes", "skip list type")?;
    let last = u32::from_be_bytes(
        o.get("LastLedgerSequence")
            .ok_or("skip sequence")?
            .value()
            .try_into()?,
    );
    let hashes = o.get("Hashes").ok_or("skip hashes")?.value();
    require(
        last >= HEIGHT
            && last < n
            && last >> 16 == HEIGHT >> 16
            && last.is_multiple_of(256)
            && hashes.len() == (((last >> 8) & 255) as usize + 1) * 32,
        "skip list bounds",
    )?;
    let offset = (((HEIGHT >> 8) & 255) as usize) * 32;
    require(
        hashes[offset..offset + 32] == input::decode(MAIN)?,
        "wrong chain",
    )
}
pub fn check(header: &RawLedgerHeader, path: &[Vec<u8>]) -> Result<()> {
    let raw = compare_state_path(header.state_root(), &key(), &acquire::refs(path))?
        .ok_or("missing chain proof")?;
    entry(raw, header.sequence())
}
pub struct Candidate {
    pub body: acquire::Ledger,
    pub parent: RawLedgerHeader,
    pub paths: acquire::Paths,
    pub chain: Vec<Vec<u8>>,
}
#[derive(Clone, Copy)]
pub enum Phase {
    Connect,
    Header,
    Proofs,
    Body,
    Commit,
}
impl Phase {
    pub fn label(self) -> &'static str {
        match self {
            Self::Connect => "connecting",
            Self::Header => "fetching headers",
            Self::Proofs => "checking parent proofs",
            Self::Body => "fetching transactions",
            Self::Commit => "committing verified data",
        }
    }
}
pub struct Attempt {
    pub seq: u32,
    pub phase: Phase,
    started: Instant,
    since: Instant,
    times: [Duration; 5],
}
impl Attempt {
    pub fn new(seq: u32) -> Self {
        let now = Instant::now();
        Self {
            seq,
            phase: Phase::Connect,
            started: now,
            since: now,
            times: [Duration::ZERO; 5],
        }
    }
    pub fn network(&self) -> [Duration; 4] {
        let [connect, header, proofs, body, _] = self.times;
        [connect, header, proofs, body]
    }
    pub fn enter(&mut self, phase: Phase) {
        let now = Instant::now();
        self.times[self.phase as usize] += now.duration_since(self.since);
        self.since = now;
        self.phase = phase;
    }
}
impl std::fmt::Display for Attempt {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut times = self.times;
        times[self.phase as usize] += self.since.elapsed();
        let [connect, headers, proofs, body, commit] = times.map(|d| d.as_millis());
        write!(
            f,
            "Ledger {} took {} ms (connect {connect}, headers {headers}, proofs {proofs}, transactions {body}, commit {commit})",
            self.seq,
            self.started.elapsed().as_millis()
        )
    }
}

fn parent_for(
    child: &RawLedgerHeader,
    local: Option<&[u8; 118]>,
    fetch: impl FnOnce() -> Result<RawLedgerHeader>,
) -> Result<RawLedgerHeader> {
    let parent = match local {
        Some(bytes) => RawLedgerHeader::try_from(bytes.as_slice())?,
        None => fetch()?,
    };
    linked(&parent, child)?;
    Ok(parent)
}
pub fn fetch(
    session: &mut wire::Session,
    (n, hash): (u32, LedgerHash),
    prepared: Option<acquire::Base>,
    first: bool,
    local: Option<&[u8; 118]>,
    attempt: &mut Attempt,
    cache: &mut acquire::ProofCache,
) -> Result<Candidate> {
    attempt.seq = n;
    attempt.enter(Phase::Header);
    require(n > HEIGHT + 1, "stale anchor")?;
    let mut data = match prepared {
        Some(data) => data,
        None => acquire::base(session, n)?,
    };
    require(data.header.sequence() == n, "wrong candidate")?;
    let h = &data.header;
    h.check_hash(hash)?;
    let parent = parent_for(h, local, || acquire::header(session, n - 1))?;
    attempt.enter(Phase::Proofs);
    let chain = if first {
        let path = acquire::walk(session, &parent, &mut Default::default(), key())?;
        check(&parent, &path)?;
        path
    } else {
        vec![]
    };
    let paths = cache.paths(session, &parent)?;
    attempt.enter(Phase::Body);
    let state = data.state.take();
    let body = acquire::body(session, data)?;
    cache.seed(&body.header, state);
    Ok(Candidate {
        body,
        parent,
        paths,
        chain,
    })
}
pub fn linked(parent: &RawLedgerHeader, child: &RawLedgerHeader) -> Result<()> {
    require(
        parent.sequence().checked_add(1) == Some(child.sequence())
            && parent.hash() == child.parent_hash()
            && parent.close_time() == child.parent_close_time()
            && parent.close_time() < child.close_time(),
        "divergent chain",
    )
}
#[test]
fn exact_parent_required() {
    let a = RawLedgerHeader::try_from(&include_bytes!("../../../tests/fixtures/109037288.bin")[..])
        .unwrap();
    let b = RawLedgerHeader::try_from(&include_bytes!("../../../tests/fixtures/109037289.bin")[..])
        .unwrap();
    linked(&a, &b).unwrap();
    let local = parent_for(&b, Some(a.wire_bytes()), || panic!("unexpected request")).unwrap();
    assert_eq!(local.hash(), a.hash());
    assert!(parent_for(&b, Some(b.wire_bytes()), || panic!("no fallback")).is_err());
    assert!(parent_for(&b, None, || Err("header unavailable".into())).is_err());
    assert!(linked(&b, &a).is_err());
    assert!(check(&b, &[]).is_err());
}
