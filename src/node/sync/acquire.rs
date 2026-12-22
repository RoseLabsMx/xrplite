//! Node references are hints. Drive traversal exclusively by content hashes.
use crate::*;
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use wire::{Fields, Session, bytes, number};
use xrplite::{
    RawLedgerHeader, TransactionLeaf,
    quorum::{ParentProofs, expand_inner},
};
pub(crate) mod pack;
type Hash = [u8; 32];
type Id = [u8; 33];
type Nodes = BTreeMap<Hash, Vec<u8>>;

#[derive(Default)]
pub struct ProofCache(Nodes);
pub const IDLE_ROUNDS: u8 = 4;
// Two old paths of up to 65 nodes, one new state root and at most
// two verified children for each idle round. Full resolution trims it.
const IDLE_NODES: usize = 2 * 65 + 1 + 2 * IDLE_ROUNDS as usize;
pub struct Ledger {
    pub header: RawLedgerHeader,
    pub rows: Vec<(Vec<u8>, Vec<u8>)>,
}
impl Ledger {
    pub fn pairs(&self) -> Vec<(&[u8], &[u8])> {
        self.rows
            .iter()
            .map(|(a, b)| (a.as_slice(), b.as_slice()))
            .collect()
    }
}
fn digest(prefix: &[u8], b: &[u8]) -> Hash {
    let mut h = Sha512::new();
    h.update(prefix);
    h.update(b);
    let mut hash = [0; 32];
    hash.copy_from_slice(&h.finalize()[..32]);
    hash
}
fn node_hash(kind: u32, node: &[u8]) -> Result<Hash> {
    let (&tag, data) = node.split_last().ok_or("empty tree node")?;
    match tag {
        2 | 3 => Ok(digest(b"MIN\0", &expand_inner(tag, data)?)),
        1 if kind == 2 && (44..=65568).contains(&data.len()) => Ok(digest(b"MLN\0", data)),
        4 if kind == 1 && data.len() > 32 => Ok(digest(b"SND\0", data)),
        _ => Err("unexpected SHAMap node".into()),
    }
}
// The initial transaction frontier follows a checked root supplied with
// the base. Depth three from its children can cover a fourth branching level.
fn request_depth(kind: u32, ids: &[Id], deep: bool) -> Option<u32> {
    match kind {
        0 => None,
        1 if !deep && ids.iter().all(|id| id[32] == 1) => Some(2),
        1 => Some(3),
        _ => Some(0),
    }
}
#[test]
fn extra_level_only_changes_immediate_transaction_children() {
    let children = [child([0; 33], 0).unwrap(), child([0; 33], 1).unwrap()];
    assert_eq!(request_depth(1, &children, false), Some(2));
    assert_eq!(request_depth(1, &children, true), Some(3));
    for deep in [true, false] {
        assert_eq!(request_depth(0, &[], deep), None);
        assert_eq!(request_depth(2, &children, deep), Some(0));
        assert_eq!(request_depth(1, &[[0; 33]], deep), Some(3));
        assert_eq!(
            request_depth(1, &[child(children[0], 1).unwrap()], deep),
            Some(3)
        );
    }
}
fn ledger_query(
    kind: u32,
    seq: u32,
    hash: Option<Hash>,
    ids: &[Id],
    deep: bool,
) -> Result<Vec<u8>> {
    require(seq > 0, "invalid sequence")?;
    let mut query = Vec::new();
    number(&mut query, 1, kind);
    if let Some(h) = hash {
        bytes(&mut query, 3, &h)
    }
    number(&mut query, 4, seq);
    for id in ids {
        bytes(&mut query, 5, id)
    }
    if let Some(depth) = request_depth(kind, ids, deep) {
        number(&mut query, 8, depth);
    }
    Ok(query)
}
fn request(
    session: &mut Session,
    kind: u32,
    seq: u32,
    hash: Option<Hash>,
    ids: &[Id],
) -> Result<(Hash, Vec<Vec<u8>>)> {
    let deep = session.deep_live && session.work == Some(telemetry::acquisition::Work::Live);
    let query = ledger_query(kind, seq, hash, ids, deep)?;
    let result = session.send(31, &query).and_then(|_| {
        let started = Instant::now();
        let start_by = session.reply_start(kind, started);
        let response = reply(seq, kind, hash, session.reply_budget(kind), |until| {
            session.next_reply_frame(start_by, until)
        })?;
        session.replied(kind, started.elapsed());
        Ok(response)
    });
    session.request_result(result.is_ok());
    result
}
fn reply(
    seq: u32,
    kind: u32,
    hash: Option<Hash>,
    budget: Duration,
    mut read: impl FnMut(Instant) -> Result<(u16, Vec<u8>)>,
) -> Result<(Hash, Vec<Vec<u8>>)> {
    // Pings and unrelated validation frames must never extend this request.
    let until = Instant::now() + budget;
    loop {
        let (t, b) = read(until)?;
        if t != 32 {
            continue;
        }
        let f = Fields::parse(&b, &[2, 3, 5, 6], &[1], 4)?;
        require(
            f.num(6)?.is_none()
                && f.num(5)?.is_none()
                && f.num(2)? == Some(seq)
                && f.num(3)? == Some(kind),
            "unexpected ledger reply",
        )?;
        let got: Hash = f.get(1)?.try_into()?;
        require(
            hash.is_none_or(|h| got == h) && !f.many.is_empty(),
            "missing or wrong ledger",
        )?;
        let mut nodes = Vec::new();
        for n in f.many {
            let m = Fields::parse(n, &[4], &[1, 2, 3], 0)?;
            require(!(m.has(3) && m.num(4)?.is_some()), "ambiguous node hint")?;
            nodes.push(m.get(1)?.to_vec())
        }
        return Ok((got, nodes));
    }
}
pub fn header(session: &mut Session, seq: u32) -> Result<RawLedgerHeader> {
    Ok(base(session, seq)?.header)
}
#[derive(Default)]
pub struct Staging {
    pub attempted: Option<u32>,
    pub body_after: Option<Instant>,
    pub ready: Option<(Instant, Base)>,
}
impl Staging {
    pub fn retain(&mut self, key: Option<(u32, xrplite::LedgerHash)>, now: Instant) {
        if let Some((start, b)) = &self.ready
            && (now.saturating_duration_since(*start) >= Duration::from_secs(4)
                || key != Some((b.header.sequence(), b.header.hash())))
        {
            self.ready = None;
        }
    }
    pub fn can_prepare(&self, now: Instant) -> bool {
        self.body_after.is_none_or(|until| now >= until)
            && self.ready.as_ref().is_some_and(|(start, b)| {
                now.saturating_duration_since(*start) < Duration::from_secs(3)
                    && b.prepared.is_none()
                    && *b.header.transaction_root().as_bytes() != [0; 32]
                    && b.tx.as_ref().and_then(|n| n.last()) != Some(&4)
            })
    }
    pub fn take(&mut self, key: (u32, xrplite::LedgerHash)) -> Option<Base> {
        self.retain(Some(key), Instant::now());
        self.ready.take().map(|(_, b)| b)
    }
}
#[test]
fn staging_is_exact_and_expires() {
    let mut s = Staging::default();
    let make = || Base {
        header: RawLedgerHeader::try_from(
            &include_bytes!("../../../tests/fixtures/109037289.bin")[..],
        )
        .unwrap(),
        state: None,
        tx: None,
        prepared: None,
    };
    let key = (109037289, make().header.hash());
    let now = Instant::now();
    s.ready = Some((now, make()));
    assert!(s.can_prepare(now));
    assert!(!s.can_prepare(now + Duration::from_secs(3)));
    s.body_after = Some(now + Duration::from_secs(30));
    assert!(!s.can_prepare(now));
    assert!(s.take((key.0 + 1, key.1)).is_none());
    s.ready = Some((now, make()));
    s.retain(Some(key), now + Duration::from_secs(4));
    assert!(s.take(key).is_none());
    s.ready = Some((now, make()));
    assert!(s.take(key).is_some());
    assert!(s.take(key).is_none());
}
pub struct Base {
    pub header: RawLedgerHeader,
    pub state: Option<Vec<u8>>,
    tx: Option<Vec<u8>>,
    prepared: Option<Nodes>,
}
fn checked(node: Option<&Vec<u8>>, kind: u32, root: Hash) -> Option<Vec<u8>> {
    let node = node?;
    if node.len() > 65569 || root == [0; 32] || node_hash(kind, node).ok()? != root {
        return None;
    }
    Some(node.clone())
}
pub fn base(session: &mut Session, seq: u32) -> Result<Base> {
    candidate_base(session, seq, None)
}
pub fn candidate_base(
    session: &mut Session,
    seq: u32,
    expected: Option<xrplite::LedgerHash>,
) -> Result<Base> {
    let (got, nodes) = request(session, 0, seq, expected.map(|h| *h.as_bytes()), &[])?;
    let h = RawLedgerHeader::try_from(nodes.first().ok_or("missing header")?.as_slice())?;
    require(
        h.sequence() == seq && h.hash().as_bytes() == &got,
        "header mismatch",
    )?;
    Ok(Base {
        prepared: None,
        state: checked(nodes.get(1), 2, h.state_root()),
        tx: checked(nodes.get(2), 1, *h.transaction_root().as_bytes()),
        header: h,
    })
}
fn child(mut id: Id, slot: usize) -> Result<Id> {
    let depth = id[32] as usize;
    require(depth < 64 && slot < 16, "invalid depth")?;
    id[depth / 2] |= (slot as u8) << if depth.is_multiple_of(2) { 4 } else { 0 };
    id[32] += 1;
    Ok(id)
}
fn vl<'a>(data: &mut &'a [u8]) -> Result<&'a [u8]> {
    let (&first, rest) = data.split_first().ok_or("missing VL")?;
    *data = rest;
    let n = match first as usize {
        1..=192 => first as usize,
        193..=240 => {
            let (&lo, r) = data.split_first().ok_or("short VL")?;
            *data = r;
            193 + 256 * (first as usize - 193) + lo as usize
        }
        241..=254 => {
            let (lo, r) = data.split_at_checked(2).ok_or("short VL")?;
            *data = r;
            12481 + 65536 * (first as usize - 241) + u16::from_be_bytes(lo.try_into()?) as usize
        }
        _ => return Err("invalid VL".into()),
    };
    let (v, r) = data.split_at_checked(n).ok_or("short VL payload")?;
    *data = r;
    Ok(v)
}
#[cfg(test)]
fn rows(
    header: RawLedgerHeader,
    seed: Option<Vec<u8>>,
    fetch: impl FnMut(&[Id]) -> Result<Vec<Vec<u8>>>,
) -> Result<Ledger> {
    rows_cached(header, seed, Nodes::new(), 0, None, fetch)
}
fn rows_cached(
    header: RawLedgerHeader,
    seed: Option<Vec<u8>>,
    mut cache: Nodes,
    mut rounds: usize,
    mut preclose: Option<wire::Preclose>,
    mut fetch: impl FnMut(&[Id]) -> Result<Vec<Vec<u8>>>,
) -> Result<Ledger> {
    let root = *header.transaction_root().as_bytes();
    let mut ledger = Ledger {
        header,
        rows: Vec::new(),
    };
    let mut todo = VecDeque::new();
    if root != [0; 32] {
        todo.push_back(([0; 33], root))
    }
    if let Some(node) = seed {
        require(node_hash(1, &node)? == root, "wrong transaction seed")?;
        cache.insert(root, node);
    }
    let mut seen = BTreeSet::new();
    while let Some(&(id, hash)) = todo.front() {
        require(
            seen.len() < 131072 && seen.insert(hash),
            "too many or repeated nodes",
        )?;
        if !cache.contains_key(&hash) {
            rounds += 1;
            require(rounds <= 128, "transaction round limit")?;
            let ids: Vec<_> = todo
                .iter()
                .filter(|(_, h)| !cache.contains_key(h))
                .take(64)
                .map(|(id, _)| *id)
                .collect();
            for node in fetch(&ids)? {
                require(cache.len() < 131072, "node limit")?;
                cache.insert(node_hash(1, &node)?, node);
            }
        }
        let node = cache.remove(&hash).ok_or("missing transaction branch")?;
        todo.pop_front();
        let (&tag, mut data) = node.split_last().ok_or("empty node")?;
        if tag == 4 {
            let tx = vl(&mut data)?;
            let meta = vl(&mut data)?;
            let leaf = TransactionLeaf::new(tx, meta)?;
            require(
                ledger.rows.len() < 65536 && data == leaf.id().as_bytes() && leaf.hash() == &hash,
                "bad transaction leaf",
            )?;
            let owned = preclose
                .as_mut()
                .and_then(|pool| pool.take(tx))
                .unwrap_or_else(|| tx.to_vec());
            ledger.rows.push((owned, meta.to_vec()))
        } else {
            for (slot, h) in expand_inner(tag, data)?
                .as_chunks::<32>()
                .0
                .iter()
                .enumerate()
            {
                if *h != [0; 32] {
                    require(todo.len() < 131072, "queue limit")?;
                    todo.push_back((child(id, slot)?, *h))
                }
            }
        }
    }
    ledger.header.check_transactions(&ledger.pairs())?;
    Ok(ledger)
}
pub fn ledger(session: &mut Session, seq: u32) -> Result<Ledger> {
    let data = base(session, seq)?;
    body(session, data)
}
pub fn body(session: &mut Session, data: Base) -> Result<Ledger> {
    let seq = data.header.sequence();
    let hash = *data.header.hash().as_bytes();
    data.finish(session.take_preclose(), |ids| {
        Ok(request(session, 1, seq, Some(hash), ids)?.1)
    })
}
impl Base {
    pub fn prepared(&self) -> bool {
        self.prepared.is_some()
    }
    pub fn prepare(&mut self, session: &mut Session) -> Result<()> {
        let seq = self.header.sequence();
        let hash = *self.header.hash().as_bytes();
        self.prepare_with(|ids| Ok(request(session, 1, seq, Some(hash), ids)?.1))
    }
    // Exactly the first missing frontier of rows(). Keep only one bounded
    // response. Full traversal and canonical checks still run at admission.
    fn prepare_with(&mut self, fetch: impl FnOnce(&[Id]) -> Result<Vec<Vec<u8>>>) -> Result<()> {
        let root = *self.header.transaction_root().as_bytes();
        require(
            self.prepared.is_none() && root != [0; 32],
            "no early transaction request",
        )?;
        let mut ids = Vec::new();
        let mut first = None;
        if let Some(seed) = &self.tx {
            let (&tag, data) = seed.split_last().ok_or("missing root")?;
            for (slot, &hash) in expand_inner(tag, data)?
                .as_chunks::<32>()
                .0
                .iter()
                .enumerate()
            {
                if hash != [0; 32] {
                    ids.push(child([0; 33], slot)?);
                    first.get_or_insert(hash);
                }
            }
        } else {
            ids.push([0; 33]);
            first = Some(root);
        }
        let expected = first.ok_or("empty branch")?;
        let nodes = fetch(&ids)?;
        require(nodes.len() <= 65536, "early node count")?;
        let mut left = 8usize * 1024 * 1024;
        let mut prepared = Nodes::new();
        for node in nodes {
            left = left.checked_sub(node.len()).ok_or("early node bytes")?;
            prepared.insert(node_hash(1, &node)?, node);
        }
        require(prepared.contains_key(&expected), "missing early branch")?;
        self.prepared = Some(prepared);
        Ok(())
    }
    fn finish(
        self,
        preclose: Option<wire::Preclose>,
        fetch: impl FnMut(&[Id]) -> Result<Vec<Vec<u8>>>,
    ) -> Result<Ledger> {
        // Only node indexing moves earlier. Count the speculative round and
        // still traverse from the exact root, check leaves and rebuild the set.
        let rounds = usize::from(self.prepared.is_some());
        rows_cached(
            self.header,
            self.tx,
            self.prepared.unwrap_or_default(),
            rounds,
            preclose,
            fetch,
        )
    }
}
pub struct Paths(pub Vec<Vec<u8>>, pub Vec<Vec<u8>>);
pub fn refs(nodes: &[Vec<u8>]) -> Vec<&[u8]> {
    nodes.iter().map(Vec::as_slice).collect()
}
impl Paths {
    pub fn compare(&self, h: &RawLedgerHeader) -> Result<xrplite::quorum::UnanchoredPresence> {
        Ok(ParentProofs {
            negative_unl: &refs(&self.0),
            amendments: &refs(&self.1),
        }
        .compare(h)?)
    }
}
pub fn walk(
    session: &mut Session,
    parent: &RawLedgerHeader,
    cache: &mut Nodes,
    key: Hash,
) -> Result<Vec<Vec<u8>>> {
    let [path] = walk_nodes(parent, cache, [key], |ids| {
        state_nodes(session, parent, ids)
    })?;
    Ok(path)
}
fn state_nodes(
    session: &mut Session,
    parent: &RawLedgerHeader,
    ids: &[Id],
) -> Result<Vec<Vec<u8>>> {
    Ok(request(
        session,
        2,
        parent.sequence(),
        Some(*parent.hash().as_bytes()),
        ids,
    )?
    .1)
}
// Advance each key as far as authenticated cache links allow. Share a request
// for distinct missing branches, without asking for siblings or extra depth.
fn walk_nodes<const N: usize>(
    parent: &RawLedgerHeader,
    cache: &mut Nodes,
    keys: [Hash; N],
    mut fetch: impl FnMut(&[Id]) -> Result<Vec<Vec<u8>>>,
) -> Result<[Vec<Vec<u8>>; N]> {
    let mut cursors = keys.map(|key| StatePath::new(parent, key));
    loop {
        let missing = frontier(&mut cursors, cache)?;
        let Some(&(_, first)) = missing.first() else {
            return Ok(cursors.map(|mut cursor| {
                cursor.path.reverse();
                cursor.path
            }));
        };
        let ids = missing.iter().map(|&(id, _)| id).collect::<Vec<_>>();
        for node in fetch(&ids)? {
            require(cache.len() < 8192, "state cache")?;
            cache.insert(node_hash(2, &node)?, node);
        }
        require(cache.contains_key(&first), "missing state path")?;
    }
}
struct StatePath {
    key: Hash,
    id: Id,
    hash: Hash,
    path: Vec<Vec<u8>>,
}
impl StatePath {
    fn new(parent: &RawLedgerHeader, key: Hash) -> Self {
        Self {
            key,
            id: [0; 33],
            hash: parent.state_root(),
            path: Vec::new(),
        }
    }
}
fn frontier(cursors: &mut [StatePath], cache: &Nodes) -> Result<Vec<(Id, Hash)>> {
    let mut missing = Vec::with_capacity(cursors.len());
    for StatePath {
        key,
        id,
        hash,
        path,
    } in cursors
    {
        while *hash != [0; 32] {
            let Some(node) = cache.get(hash) else {
                if !missing.contains(&(*id, *hash)) {
                    missing.push((*id, *hash));
                }
                break;
            };
            path.push(node.clone());
            let (&tag, data) = node.split_last().ok_or("empty node")?;
            if tag == 1 {
                *hash = [0; 32];
                break;
            }
            let d = id[32] as usize;
            require(d < 64, "state depth")?;
            let slot = usize::from(if d.is_multiple_of(2) {
                key[d / 2] >> 4
            } else {
                key[d / 2] & 15
            });
            *hash = expand_inner(tag, data)?.as_chunks::<32>().0[slot];
            *id = child(*id, slot)?;
        }
    }
    Ok(missing)
}
fn registry_keys() -> [Hash; 2] {
    [digest(b"", b"\0N"), digest(b"", b"\0f")]
}
pub fn state_object(
    session: &mut Session,
    parent: &RawLedgerHeader,
    key: Hash,
) -> Result<Option<Vec<u8>>> {
    let path = walk(session, parent, &mut Nodes::new(), key)?;
    Ok(
        xrplite::quorum::compare_state_path(parent.state_root(), &key, &refs(&path))?
            .map(<[u8]>::to_vec),
    )
}
impl ProofCache {
    pub fn seed(&mut self, h: &RawLedgerHeader, node: Option<Vec<u8>>) {
        if let Some(n) = node
            && node_hash(2, &n).ok() == Some(h.state_root())
        {
            self.0.insert(h.state_root(), n);
        }
    }
    // One paced request. Retain only children named by the exact parent's
    // authenticated paths, even if the peer returns unrelated siblings.
    pub fn prepare_round(&mut self, session: &mut Session, parent: &RawLedgerHeader) -> Result<()> {
        self.prepare_with(parent, |ids| state_nodes(session, parent, ids))
    }
    fn prepare_with(
        &mut self,
        parent: &RawLedgerHeader,
        fetch: impl FnOnce(&[Id]) -> Result<Vec<Vec<u8>>>,
    ) -> Result<()> {
        let mut cursors = registry_keys().map(|key| StatePath::new(parent, key));
        let missing = frontier(&mut cursors, &self.0)?;
        let Some(&(_, first)) = missing.first() else {
            return Ok(());
        };
        let ids = missing.iter().map(|&(id, _)| id).collect::<Vec<_>>();
        let reply = fetch(&ids)?;
        require(reply.len() <= ids.len(), "extra state nodes")?;
        let mut additions = Nodes::new();
        for node in reply {
            let hash = node_hash(2, &node)?;
            require(
                missing.iter().any(|&(_, h)| h == hash),
                "unexpected state node",
            )?;
            additions.insert(hash, node);
        }
        require(
            additions.contains_key(&first) && self.0.len() + additions.len() <= IDLE_NODES,
            "incomplete state round",
        )?;
        self.0.extend(additions);
        Ok(())
    }
    pub fn cached_registry(
        &mut self,
        parent: &RawLedgerHeader,
    ) -> Result<BTreeSet<xrplite::evidence::PublicKey>> {
        // Refuse a network miss without evicting useful checked branches.
        let [negative, amendments] = walk_nodes(parent, &mut self.0, registry_keys(), |_| {
            Err("uncached branch".into())
        })?;
        Ok(ParentProofs {
            negative_unl: &refs(&negative),
            amendments: &refs(&amendments),
        }
        .registry(parent)?)
    }
    pub fn paths(&mut self, session: &mut Session, parent: &RawLedgerHeader) -> Result<Paths> {
        self.resolve(parent, |ids| state_nodes(session, parent, ids))
    }
    // A transport timeout is not a negative proof. Keep only the two prefixes
    // reachable from this parent, never the full scratch map of peer replies.
    fn recover_prefix(parent: &RawLedgerHeader, cache: &Nodes) -> Result<Nodes> {
        let mut cursors = registry_keys().map(|key| StatePath::new(parent, key));
        frontier(&mut cursors, cache)?;
        let mut checked = Nodes::new();
        for node in cursors.into_iter().flat_map(|c| c.path) {
            let hash = node_hash(2, &node)?;
            require(cache.get(&hash) == Some(&node), "state prefix mismatch")?;
            checked.insert(hash, node);
        }
        Ok(checked)
    }
    fn resolve(
        &mut self,
        parent: &RawLedgerHeader,
        fetch: impl FnMut(&[Id]) -> Result<Vec<Vec<u8>>>,
    ) -> Result<Paths> {
        let mut cache = std::mem::take(&mut self.0);
        let [negative, amendments] = match walk_nodes(parent, &mut cache, registry_keys(), fetch) {
            Ok(paths) => paths,
            Err(e) => {
                if e.is::<wire::Timeout>() {
                    self.0 = Self::recover_prefix(parent, &cache)?;
                }
                return Err(e);
            }
        };
        let p = Paths(negative, amendments);
        p.compare(parent)?;
        let mut checked = Nodes::new();
        for node in p.0.iter().chain(&p.1) {
            checked.insert(node_hash(2, node)?, node.clone());
        }
        self.0 = checked;
        Ok(p)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn named_base_matches_protoc_and_rejects_wrong_identity() {
        let header = include_bytes!("../../../tests/fixtures/109037289.bin");
        let h = RawLedgerHeader::try_from(&header[..]).unwrap();
        let hash = *h.hash().as_bytes();
        let n = h.sequence();
        assert_eq!(
            hex(&ledger_query(0, n, None, &[], false).unwrap()),
            "080020E98DFF33"
        );
        assert_eq!(
            hex(&ledger_query(0, n, Some(hash), &[], true).unwrap()),
            "08001A204696C29D97A415468856197E4CFB3FF5B5CD8BBEB1C51F4D7BCD4C9906B87FD920E98DFF33"
        );
        let mut data = vec![];
        bytes(&mut data, 1, &hash);
        number(&mut data, 2, n);
        number(&mut data, 3, 0);
        let mut node = vec![];
        bytes(&mut node, 1, header);
        bytes(&mut data, 4, &node);
        let read = |seq, id| {
            reply(seq, 0, Some(id), Duration::from_secs(1), |_| {
                Ok((32, data.clone()))
            })
        };
        assert_eq!(read(n, hash).unwrap().1, [header.as_slice()]);
        assert!(read(n + 1, hash).is_err());
        assert!(read(n, [0; 32]).is_err());
    }
    #[test]
    fn unrelated_frames_cannot_extend_a_request() {
        let mut first = None;
        let mut frames = 0;
        let r = reply(109048652, 0, None, Duration::from_millis(1500), |until| {
            assert_eq!(*first.get_or_insert(until), until);
            frames += 1;
            if frames < 4 {
                return Ok((41, vec![]));
            }
            Err(io::Error::from(io::ErrorKind::TimedOut).into())
        });
        assert!(r.is_err());
        assert_eq!(frames, 4);
    }
    #[test]
    fn bad_tree() {
        let h = || {
            RawLedgerHeader::try_from(&include_bytes!("../../../tests/fixtures/109037289.bin")[..])
                .unwrap()
        };
        assert!(rows(h(), None, |_| Ok(vec![])).is_err());
        assert!(rows(h(), None, |_| Ok(vec![vec![0; 513]])).is_err());
        assert!(vl(&mut &[255][..]).is_err());
        assert!(child([64; 33], 0).is_err());
    }
}
#[cfg(test)]
#[test]
fn public_ledger() {
    use crate::input::decode;
    use serde_json::json;
    let mut lines = include_str!("../../../tests/fixtures/109037289.txt").lines();
    let mut first = lines.next().unwrap().split_whitespace();
    let raw = first.next().unwrap();
    let hash = first.next().unwrap();
    let tx: Vec<_> = lines
        .map(|l| {
            let mut f = l.split_whitespace();
            json!({"tx_blob":f.next(),"meta_blob":f.next(),"hash":f.next()})
        })
        .collect();
    let fixture = json!({"result":{"status":"success","ledger_index":109037289,"ledger_hash":hash,"ledger":{"closed":true,"ledger_data":raw,"transactions":tx}}});
    let paired = xrplite::ingest::compare_body(fixture.to_string().as_bytes(), 109037289).unwrap();
    assert_eq!(paired.rows.len(), 83);
    let mut nodes = Vec::new();
    fn tree(depth: usize, items: &[(&str, Vec<u8>)], nodes: &mut Vec<Vec<u8>>) -> Hash {
        let node = if items.len() == 1 {
            items[0].1.clone()
        } else {
            let mut full = vec![0; 512];
            let mut sparse = Vec::new();
            for slot in 0..16 {
                let group: Vec<_> = items
                    .iter()
                    .filter(|(k, _)| {
                        u8::from_str_radix(&k[depth..depth + 1], 16).unwrap() == slot as u8
                    })
                    .cloned()
                    .collect();
                if !group.is_empty() {
                    let h = tree(depth + 1, &group, nodes);
                    full[slot * 32..slot * 32 + 32].copy_from_slice(&h);
                    sparse.extend(h);
                    sparse.push(slot as u8)
                }
            }
            if sparse.len() < 396 {
                sparse.push(3);
                sparse
            } else {
                full.push(2);
                full
            }
        };
        let h = node_hash(1, &node).unwrap();
        nodes.push(node);
        h
    }
    let mut items = Vec::new();
    for t in &tx {
        let mut leaf = Vec::new();
        for field in ["tx_blob", "meta_blob"] {
            let b = decode(t[field].as_str().unwrap()).unwrap();
            let n = b.len();
            if n <= 192 {
                leaf.push(n as u8)
            } else if n <= 12480 {
                leaf.extend([193 + ((n - 193) >> 8) as u8, (n - 193) as u8])
            } else {
                leaf.extend([
                    241 + ((n - 12481) >> 16) as u8,
                    ((n - 12481) >> 8) as u8,
                    (n - 12481) as u8,
                ])
            }
            leaf.extend(b)
        }
        let id = t["hash"].as_str().unwrap();
        leaf.extend(decode(id).unwrap());
        leaf.push(4);
        items.push((id, leaf))
    }
    tree(0, &items, &mut nodes);
    let h = || RawLedgerHeader::try_from(decode(raw).unwrap().as_slice()).unwrap();
    let ledger = rows(h(), None, |_| Ok(nodes.clone())).unwrap();
    assert_eq!(ledger.header.hash().to_string(), hash);
    assert_eq!(ledger.rows.len(), 83);
    let traffic = std::sync::Arc::new(wire::Traffic::default());
    let mut pool = wire::Preclose::new(Instant::now(), traffic.clone());
    let mut frame = Vec::new();
    bytes(&mut frame, 1, &ledger.rows[0].0);
    number(&mut frame, 2, 2);
    pool.observe(&frame);
    let cached = rows_cached(
        h(),
        None,
        Nodes::new(),
        0,
        Some(pool),
        |_| Ok(nodes.clone()),
    )
    .unwrap();
    assert_eq!(cached.rows, ledger.rows);
    assert_eq!(
        traffic
            .preclose_hit
            .load(std::sync::atomic::Ordering::Relaxed),
        1
    );
    let seed = checked(nodes.last(), 1, *h().transaction_root().as_bytes()).unwrap();
    assert!(checked(nodes.first(), 1, *h().transaction_root().as_bytes()).is_none());
    for tx in [None, Some(seed.clone())] {
        let mut b = Base {
            header: h(),
            state: None,
            tx,
            prepared: None,
        };
        let seeded = b.tx.is_some();
        b.prepare_with(|ids| {
            assert!(!ids.is_empty());
            assert!(ids.iter().all(|id| id[32] == u8::from(seeded)));
            if seeded {
                Ok(nodes[..nodes.len() - 1].to_vec())
            } else {
                Ok(vec![nodes.last().unwrap().clone()])
            }
        })
        .unwrap();
        assert!(
            b.prepare_with(|_| panic!("second speculative request"))
                .is_err()
        );
        let mut calls = 0;
        let done = b
            .finish(None, |ids| {
                calls += 1;
                assert!(ids.iter().all(|id| id[32] == 1));
                Ok(nodes[..nodes.len() - 1].to_vec())
            })
            .unwrap();
        assert_eq!(calls, usize::from(!seeded));
        assert_eq!(done.rows, ledger.rows);
    }
    let mut bad = Base {
        header: h(),
        state: None,
        tx: None,
        prepared: None,
    };
    assert!(bad.prepare_with(|_| Ok(vec![nodes[0].clone()])).is_err());
    assert!(!bad.prepared());
    bad.prepare_with(|_| Ok(vec![seed.clone()])).unwrap();
    assert!(bad.finish(None, |_| Ok(Vec::new())).is_err());
    let seeded = rows(h(), Some(seed), |ids| {
        assert!(ids.iter().all(|id| id[32] == 1));
        Ok(nodes[..nodes.len() - 1].to_vec())
    })
    .unwrap();
    assert_eq!(seeded.rows, ledger.rows);
    nodes[0][10] ^= 1;
    assert!(rows(h(), None, |_| Ok(nodes.clone())).is_err());
}

#[test]
fn failed_idle_round_and_timed_out_probe_resume_from_checked_prefixes() {
    let fixture: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/policy.json")).unwrap();
    let parent =
        RawLedgerHeader::try_from(support::bytes(&fixture["parent"]["header"]).as_slice()).unwrap();
    let proof = &fixture["parent"]["proof"];
    let paths = ["negative", "amendments"].map(|name| {
        proof[name]
            .as_array()
            .unwrap()
            .iter()
            .map(support::bytes)
            .collect::<Vec<_>>()
    });
    let mut cache = ProofCache::default();
    cache.seed(&parent, paths[0].last().cloned());
    assert_eq!(cache.0.len(), 1);
    assert!(
        cache
            .prepare_with(&parent, |_| Err(wire::Timeout.into()))
            .is_err()
    );
    assert_eq!(cache.0.len(), 1);
    // Keep an exact path child from a complete earlier round. An unrelated
    // node in the scratch map must not survive the next socket timing out.
    let mut calls = 0;
    let err = cache
        .resolve(&parent, |ids| {
            calls += 1;
            if calls == 1 {
                assert_eq!(ids.len(), 2);
                Ok(vec![paths[0][paths[0].len() - 2].clone(), vec![1; 45]])
            } else {
                Err(wire::Timeout.into())
            }
        })
        .err()
        .unwrap();
    assert!(err.is::<wire::Timeout>());
    assert_eq!(calls, 2);
    assert_eq!(cache.0.len(), 2);
    assert!(cache.cached_registry(&parent).is_err());
    let mut resumed = 0;
    let recovered = cache
        .resolve(&parent, |ids| {
            assert!(ids.iter().all(|id| id[32] != 0));
            resumed += 1;
            Ok(paths.iter().flatten().cloned().collect())
        })
        .unwrap();
    assert_eq!(resumed, 1);
    assert_eq!([recovered.0, recovered.1], paths);
    // A non-transport failure still invalidates the walk.
    cache.0.remove(&parent.state_root());
    assert!(cache.resolve(&parent, |_| Err("bad proof".into())).is_err());
    assert!(cache.0.is_empty());
}
#[test]
fn writer_rechecks_cached_proofs_on_a_new_route() {
    let f: serde_json::Value =
        serde_json::from_str(include_str!("../../../tests/fixtures/policy.json")).unwrap();
    let header = |name: &str| {
        RawLedgerHeader::try_from(support::bytes(&f[name]["header"]).as_slice()).unwrap()
    };
    let parent = header("parent");
    let proof = &f["parent"]["proof"];
    let nodes = ["negative", "amendments"]
        .into_iter()
        .flat_map(|name| proof[name].as_array().unwrap().iter().map(support::bytes))
        .collect::<Vec<_>>();
    let mut cache = ProofCache::default();
    let seed = nodes
        .iter()
        .find_map(|node| checked(Some(node), 2, parent.state_root()))
        .unwrap();
    // The initial shared root must be requested only once. A partial
    // response must not turn a missing path into proof of absence.
    let mut calls = 0;
    assert!(
        cache
            .resolve(&parent, |ids| {
                calls += 1;
                if calls == 1 {
                    assert_eq!(ids, &[[0; 33]]);
                    Ok(vec![seed.clone()])
                } else {
                    assert_eq!(ids.len(), 2);
                    Ok(Vec::new())
                }
            })
            .is_err()
    );
    assert_eq!(calls, 2);
    assert!(cache.0.is_empty());
    cache.seed(&parent, Some(seed));
    assert!(cache.0.contains_key(&parent.state_root()));
    let mut idle = ProofCache(cache.0.clone());
    assert!(idle.prepare_with(&parent, |_| Ok(nodes.clone())).is_err());
    assert_eq!(idle.0, cache.0);
    idle.prepare_with(&parent, |ids| {
        assert_eq!(ids.len(), 2);
        let mut cursors = registry_keys().map(|k| StatePath::new(&parent, k));
        let missing = frontier(&mut cursors, &cache.0)?;
        Ok(missing
            .iter()
            .map(|(_, hash)| {
                nodes
                    .iter()
                    .find(|n| node_hash(2, n).unwrap() == *hash)
                    .unwrap()
                    .clone()
            })
            .collect())
    })
    .unwrap();
    assert_eq!(idle.0.len(), 3);
    let mut cold = 0;
    let first = cache
        .resolve(&parent, |id| {
            assert_eq!(id.len(), 2);
            assert_ne!(id[0], id[1]);
            cold += 1;
            Ok(nodes.clone())
        })
        .unwrap();
    assert_eq!(cold, 1);
    let staged = idle.resolve(&parent, |_| Ok(nodes.clone())).unwrap();
    assert_eq!(staged.0, first.0);
    assert_eq!(staged.1, first.1);
    assert!(cache.cached_registry(&header("divergent")).is_err());
    // This synthetic policy is independently pinned and lacks current
    // Mainnet rules. Both paths must resolve, then registry must reject it.
    assert!(matches!(
        cache
            .cached_registry(&parent)
            .unwrap_err()
            .downcast_ref::<xrplite::quorum::Error>(),
        Some(xrplite::quorum::Error::Rules)
    ));
    let second = cache
        .resolve(&parent, |_| Err("unexpected network request".into()))
        .unwrap();
    assert_eq!(first.0, second.0);
    assert_eq!(first.1, second.1);
    assert!(
        cache
            .resolve(&header("divergent"), |_| Err("no changed branches".into()))
            .is_err()
    );
    assert!(cache.0.is_empty());
    cache.resolve(&parent, |_| Ok(nodes.clone())).unwrap();
    cache.0.get_mut(&parent.state_root()).unwrap()[0] ^= 1;
    assert!(cache.resolve(&parent, |_| Err("no repair".into())).is_err());
}
