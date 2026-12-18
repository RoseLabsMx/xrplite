//! Bounded XRPH v2 reconstruction. State patches are consumed for page
//! consistency and discarded. No state snapshot or execution is imported.
use super::archive::{Cursor, Hash, Segment, sha};
use crate::*;
use sha2::Sha256;
use std::collections::BTreeMap;
use xrplite::RawLedgerHeader;

const RECORD: usize = 16 << 20;
const SECTION: usize = 128 << 20;
const EXPANDED: usize = 384 << 20;
// Canonical records include state patches streamed into the digest. Only
// transaction and metadata bytes are retained past the current ledger.
const CANONICAL: u64 = 512 << 20;
const ITEMS: usize = 2_000_000;
const ATOMS: usize = 4_000_000;
fn at<T>(v: &[T], i: usize) -> Result<&T> {
    v.get(i).ok_or_else(|| "dictionary index".into())
}
fn half(prefix: &[u8], v: &[u8]) -> Hash {
    let mut h = Sha512::new();
    h.update(prefix);
    h.update(v);
    let mut out = [0; 32];
    out.copy_from_slice(&h.finalize()[..32]);
    out
}
impl<'a> Cursor<'a> {
    fn var(&mut self) -> Result<u64> {
        let mut n = 0;
        for shift in (0..64).step_by(7) {
            let b = self.byte()?;
            require(
                (shift == 0 || b != 0) && (shift < 63 || b <= 1),
                "archive varint",
            )?;
            n |= u64::from(b & 127) << shift;
            if b < 128 {
                return Ok(n);
            }
        }
        Err("archive integer".into())
    }
    fn limit(&mut self, max: usize) -> Result<usize> {
        let n = usize::try_from(self.var()?)?;
        require(n <= max, "archive count")?;
        Ok(n)
    }
    fn id(&mut self) -> Result<usize> {
        self.limit(ITEMS)
    }
    fn blob(&mut self) -> Result<&'a [u8]> {
        let len = self.limit(RECORD)?;
        self.take(len)
    }
    fn u16(&mut self) -> Result<u16> {
        Ok(u16::from_le_bytes(self.take(2)?.try_into()?))
    }
}

// Store offsets into the bounded dictionary so 4M atoms fit the same
// space as the previous 2M (usize, slice) entries on 64-bit hosts.
struct Atom {
    field: u32,
    start: u32,
    end: u32,
}
struct Dict<'a> {
    raw: &'a [u8],
    fields: Vec<&'a [u8]>,
    values: Vec<&'a [u8]>,
    hashes: Vec<Hash>,
    atoms: Vec<Atom>,
    shapes: Vec<Vec<usize>>,
}
fn recipe(
    r: &mut Cursor<'_>,
    values: &[&[u8]],
    txs: &[Hash],
    headers: &[Hash],
    depth: usize,
    recipes: &[&[u8]],
) -> Result<Hash> {
    require(depth < 16, "hash recipe cycle")?;
    let mode = r.byte()?;
    match mode {
        0 => Ok(r.take(32)?.try_into()?),
        1 => Ok(*at(txs, r.id()?)?),
        10 => Ok(*at(headers, r.id()?)?),
        9 => {
            let root = recipe(
                &mut Cursor(at(recipes, r.id()?)?),
                values,
                txs,
                headers,
                depth + 1,
                recipes,
            )?;
            let page = r.var()?;
            require(page > 0, "directory page")?;
            Ok(half(
                b"\0d",
                &[root.as_slice(), &page.to_be_bytes()].concat(),
            ))
        }
        2..=8 => {
            let (prefix, sizes): (&[u8], &[usize]) = match mode {
                2 => (b"\0a", &[20]),
                3 => (b"\0o", &[20, 4]),
                4 => (b"\0r", &[20, 20, 20]),
                5 => (b"\0T", &[20, 4]),
                6 => (b"\0C", &[20, 4]),
                7 => (b"\0O", &[20]),
                _ => (b"\0B", &[20, 20, 20, 20]),
            };
            let mut data = Vec::new();
            for &len in sizes {
                let v = at(values, r.id()?)?;
                require(v.len() == len, "key field size")?;
                data.extend_from_slice(v);
            }
            let mut key = half(prefix, &data);
            if mode == 8 {
                let suffix = at(values, r.id()?)?;
                require(suffix.len() == 8, "book suffix")?;
                key[24..].copy_from_slice(suffix);
            }
            Ok(key)
        }
        _ => Err("unknown recipe".into()),
    }
}
impl<'a> Dict<'a> {
    fn parse(raw: &'a [u8], txs: &[Hash], headers: &[Hash]) -> Result<Self> {
        let mut r = Cursor(raw);
        require(r.take(4)? == b"XHD2", "dictionary format")?;
        let mut fields = vec![];
        for _ in 0..r.limit(65536)? {
            let h = r.blob()?;
            require((1..=3).contains(&h.len()), "field size")?;
            fields.push(h)
        }
        let mut values = vec![];
        for _ in 0..r.id()? {
            values.push(r.blob()?)
        }
        let mut recipes = vec![];
        for _ in 0..r.id()? {
            let start = r.0;
            let mode = r.byte()?;
            if mode == 0 {
                r.take(32)?;
            } else {
                for _ in 0..*at(&[0, 1, 1, 2, 3, 2, 2, 1, 5, 1, 1], mode as usize)? {
                    r.id()?;
                }
                if mode == 9 {
                    r.var()?;
                }
            }
            recipes.push(&start[..start.len() - r.0.len()]);
        }
        let hashes = recipes
            .iter()
            .map(|raw| recipe(&mut Cursor(raw), &values, txs, headers, 0, &recipes))
            .collect::<Result<Vec<_>>>()?;
        let count = r.var()?;
        require(count <= ATOMS as u64, "atom table limit")?;
        let count = count as usize;
        require(count <= r.0.len() / 3, "atom table truncated")?;
        let mut atoms = Vec::new();
        atoms.try_reserve_exact(count)?;
        for _ in 0..count {
            let hid = r.id()?;
            at(&fields, hid)?;
            let start = r.0;
            let tag = r.limit(4)?;
            r.id()?;
            let extra = match tag {
                3 => 2,
                4 => r.limit(RECORD / 32)?,
                _ => 0,
            };
            for _ in 0..extra {
                r.id()?;
            }
            atoms.push(Atom {
                field: hid.try_into()?,
                start: (raw.len() - start.len()).try_into()?,
                end: (raw.len() - r.0.len()).try_into()?,
            });
        }
        let mut shapes = vec![];
        let mut left = ITEMS;
        for _ in 0..r.limit(65536)? {
            let len = r.limit(65536.min(left))?;
            left -= len;
            let mut shape = Vec::with_capacity(len);
            for _ in 0..len {
                let id = r.id()?;
                at(&fields, id)?;
                shape.push(id);
            }
            shapes.push(shape);
        }
        r.end()?;
        Ok(Self {
            raw,
            fields,
            values,
            hashes,
            atoms,
            shapes,
        })
    }
    fn atom(&self, id: usize, out: &mut Output) -> Result<()> {
        let atom = at(&self.atoms, id)?;
        out.add(at(&self.fields, atom.field as usize)?)?;
        let mut r = Cursor(
            self.raw
                .get(atom.start as usize..atom.end as usize)
                .ok_or("atom offset")?,
        );
        let tag = r.limit(4)?;
        let i = r.id()?;
        match tag {
            0 => out.add(at(&self.values, i)?)?,
            1 => out.add(at(&self.hashes, i)?)?,
            2 => {
                let v = at(&self.values, i)?;
                require(v.len() == 20, "account")?;
                out.add(&[20])?;
                out.add(v)?;
            }
            3 => {
                for (id, len) in [(i, 8), (r.id()?, 20), (r.id()?, 20)] {
                    let v = at(&self.values, id)?;
                    require(v.len() == len, "amount")?;
                    out.add(v)?;
                }
            }
            _ => {
                let prefix = at(&self.values, i)?;
                let n = r.limit(RECORD / 32)?;
                let size = match **prefix {
                    [a @ 0..=192] => usize::from(a),
                    [a @ 193..=240, b] => 193 + usize::from(a - 193) * 256 + usize::from(b),
                    [a @ 241..=254, b, c] => {
                        12481 + usize::from(a - 241) * 65536 + usize::from(b) * 256 + usize::from(c)
                    }
                    _ => return Err("vector prefix".into()),
                };
                require(n * 32 == size, "vector length")?;
                out.add(prefix)?;
                for _ in 0..n {
                    out.add(at(&self.hashes, r.id()?)?)?;
                }
            }
        }
        r.end()
    }
    fn view(
        &self,
        r: &mut Cursor<'_>,
        key: usize,
        cache: &mut Cache,
        out: &mut Output,
    ) -> Result<()> {
        let shape = at(&self.shapes, r.id()?)?;
        let mask = r.take(shape.len().div_ceil(8))?;
        if !shape.len().is_multiple_of(8) {
            require(
                mask.last().is_some_and(|b| b >> (shape.len() % 8) == 0),
                "extra view mask bits",
            )?;
        }
        for (j, &field) in shape.iter().enumerate() {
            if mask[j / 8] & (1 << (j % 8)) != 0 {
                let id = r.limit(ATOMS - 1)?;
                require(
                    at(&self.atoms, id)?.field as usize == field && cache.len() < ITEMS,
                    "view reference",
                )?;
                cache.insert((key, field), id);
            }
            self.atom(*cache.get(&(key, field)).ok_or("missing anchor")?, out)?;
        }
        Ok(())
    }
    fn node(
        &self,
        r: &mut Cursor<'_>,
        cache: &mut Cache,
        out: &mut Output,
        depth: u8,
    ) -> Result<()> {
        require(depth <= 64, "metadata depth")?;
        let tag = r.byte()?;
        if tag == 0 {
            return self.atom(r.limit(ATOMS - 1)?, out);
        }
        out.add(at(&self.fields, r.id()?)?)?;
        let end = r.blob()?;
        require((1..=3).contains(&end.len()), "metadata end")?;
        match tag {
            1 => {
                for _ in 0..r.limit(1_000_000)? {
                    self.node(r, cache, out, depth + 1)?;
                }
            }
            2 => {
                let key = r.id()?;
                at(&self.hashes, key)?;
                match r.byte()? {
                    0 => {}
                    1 => clear(cache, key),
                    _ => return Err("view reset".into()),
                }
                self.view(r, key, cache, out)?;
            }
            _ => return Err("metadata tag".into()),
        }
        out.add(end)
    }
}
type Cache = BTreeMap<(usize, usize), usize>;
fn clear(cache: &mut Cache, key: usize) {
    while let Some((&id, _)) = cache.range((key, 0)..=(key, usize::MAX)).next() {
        cache.remove(&id);
    }
}
struct Output {
    data: Vec<u8>,
    remaining: usize,
}
impl Output {
    fn new(remaining: usize) -> Self {
        Self {
            data: Vec::with_capacity(remaining),
            remaining,
        }
    }
    fn add(&mut self, bytes: &[u8]) -> Result<()> {
        self.remaining = self
            .remaining
            .checked_sub(bytes.len())
            .ok_or("record expansion")?;
        self.data.extend_from_slice(bytes);
        Ok(())
    }
    fn finish(self) -> Result<Vec<u8>> {
        require(self.remaining == 0, "record length")?;
        Ok(self.data)
    }
}

#[derive(Default)]
struct Records {
    digest: Sha256,
    offset: u64,
    index: Vec<u8>,
}
impl Records {
    fn start(&mut self, n: u32) {
        self.index.extend(n.to_le_bytes());
        self.index.extend(self.offset.to_le_bytes());
    }
    fn add(&mut self, data: &[u8]) -> Result<()> {
        self.offset = self
            .offset
            .checked_add(data.len() as u64)
            .ok_or("offset overflow")?;
        require(
            self.offset <= CANONICAL.saturating_sub(self.index.len() as u64),
            "canonical segment size",
        )?;
        self.digest.update(data);
        Ok(())
    }
    fn verify(mut self, expected: Hash) -> Result<()> {
        self.digest.update(self.index);
        let actual: Hash = self.digest.finalize().into();
        require(actual == expected, "canonical archive checksum")
    }
}
struct Page {
    first: u32,
    count: u32,
    txs: u32,
    digest: Hash,
}
fn section(bytes: &[u8], size: usize) -> Result<Vec<u8>> {
    require(
        zstd::zstd_safe::find_frame_compressed_size(bytes) == Ok(bytes.len()),
        "invalid zstd frame",
    )?;
    let mut d = zstd::bulk::Decompressor::new()?;
    d.set_parameter(zstd::zstd_safe::DParameter::WindowLogMax(27))?;
    let data = d.decompress(bytes, size)?;
    require(data.len() == size, "section length")?;
    Ok(data)
}
pub(super) fn unpack(
    raw: &[u8],
    segment: &Segment,
    mut active: impl FnMut() -> bool,
) -> Result<Vec<acquire::Ledger>> {
    require(
        raw.len() >= 82
            && raw.len() <= 128 << 20
            && raw.len() as u64 == segment.size
            && sha(raw) == segment.hash,
        "segment digest",
    )?;
    let (body, trailer) = raw.split_at(raw.len() - 32);
    require(sha(body) == trailer, "segment trailer")?;
    let mut r = Cursor(body);
    require(
        r.take(4)? == b"XRPH"
            && r.u16()? == 2
            && r.u32()? == segment.first
            && r.u32()? == segment.count,
        "segment identity",
    )?;
    let block = u32::from(r.u16()?);
    let count = usize::from(r.u16()?);
    require(
        (1..=256).contains(&block)
            && (1..=4096).contains(&segment.count)
            && count == segment.count.div_ceil(block) as usize,
        "page count",
    )?;
    let digest = r.take(32)?.try_into()?;
    let mut pages = vec![];
    let mut nt = 0;
    let end = segment
        .first
        .checked_add(segment.count)
        .ok_or("range overflow")?;
    for i in 0..count {
        let first = segment.first + i as u32 * block;
        let size = block.min(end - first);
        require(
            r.u32()? == first && r.u32()? == size && r.u32()? == nt,
            "page range",
        )?;
        let txs = r.u32()?;
        nt = nt.checked_add(txs).ok_or("transaction count")?;
        require(nt <= 1_000_000, "transaction bound")?;
        pages.push(Page {
            first,
            count: size,
            txs,
            digest: r.take(32)?.try_into()?,
        });
    }
    let mut sections = vec![];
    let mut left = EXPANDED;
    for _ in 0..2 * count + 1 {
        let size = r.u32()? as usize;
        let len = r.u32()? as usize;
        require(size <= SECTION.min(left) && len > 0, "section bound")?;
        left -= size;
        let hash: Hash = r.take(32)?.try_into()?;
        sections.push((size, len, hash));
    }
    let mut frames = vec![];
    for (size, len, hash) in sections {
        let b = r.take(len)?;
        require(sha(b) == hash, "section digest")?;
        frames.push((b, size));
    }
    r.end()?;
    let read = |i: usize| section(frames[i].0, frames[i].1);
    let mut retained = EXPANDED;
    let mut ledgers: Vec<acquire::Ledger> = vec![];
    let mut txs = vec![];
    let mut headers = vec![];
    for (i, page) in pages.iter().enumerate() {
        require(active(), "segment cancelled")?;
        let bytes = read(2 * i + 1)?;
        let mut r = Cursor(&bytes);
        require(r.limit(256)? == page.count as usize, "transaction page")?;
        let before = txs.len();
        for seq in page.first..page.first + page.count {
            require(r.u32()? == seq, "ledger sequence")?;
            let header = RawLedgerHeader::try_from(r.blob()?)?;
            require(header.sequence() == seq, "header sequence")?;
            headers.push(*header.hash().as_bytes());
            let mut rows = vec![];
            for _ in 0..r.limit(65536)? {
                require(txs.len() - before < page.txs as usize, "extra transaction")?;
                let tx = r.blob()?;
                retained = retained
                    .checked_sub(tx.len())
                    .ok_or("retained segment size")?;
                txs.push(half(b"TXN\0", tx));
                rows.push((tx.to_vec(), Vec::new()));
            }
            ledgers.push(acquire::Ledger { header, rows });
        }
        require(txs.len() - before == page.txs as usize, "page transactions")?;
        r.end()?;
    }
    let raw_dict = read(0)?;
    let dict = Dict::parse(&raw_dict, &txs, &headers)?;
    let mut all = Records::default();
    for (i, page) in pages.iter().enumerate() {
        require(active(), "segment cancelled")?;
        let bytes = read(2 * i + 2)?;
        let mut r = Cursor(&bytes);
        require(r.limit(256)? == page.count as usize, "metadata page")?;
        let mut cache = Cache::new();
        let mut local = Records::default();
        for seq in page.first..page.first + page.count {
            require(active(), "segment cancelled")?;
            let l = &mut ledgers[(seq - segment.first) as usize];
            let n = l.rows.len();
            require(r.limit(65536)? == n, "metadata count")?;
            let mut room = 32usize << 20;
            for _ in 0..n {
                let idx = r.limit(n - 1)?;
                let len = r.limit(RECORD.min(room))?;
                require(len > 0 && l.rows[idx].1.is_empty(), "metadata permutation")?;
                room -= len;
                retained = retained.checked_sub(len).ok_or("retained segment size")?;
                let mut out = Output::new(len);
                match r.byte()? {
                    0 => out.add(r.blob()?)?,
                    1 => {
                        for _ in 0..r.limit(65536)? {
                            dict.node(&mut r, &mut cache, &mut out, 0)?;
                        }
                    }
                    _ => return Err("metadata mode".into()),
                }
                l.rows[idx].1 = out.finish()?;
            }
            all.start(seq);
            local.start(seq);
            let mut emit = |b: &[u8]| -> Result<()> {
                all.add(b)?;
                local.add(b)
            };
            emit(&seq.to_le_bytes())?;
            emit(&118u32.to_le_bytes())?;
            emit(l.header.wire_bytes())?;
            emit(&(n as u32).to_le_bytes())?;
            for (tx, meta) in &l.rows {
                for part in [tx, meta] {
                    emit(&(part.len() as u32).to_le_bytes())?;
                    emit(part)?;
                }
            }
            let patches = r.limit(1_000_000)?;
            emit(&(patches as u32).to_le_bytes())?;
            let mut prior = None;
            for _ in 0..patches {
                let id = r.id()?;
                let key = *at(&dict.hashes, id)?;
                require(prior.is_none_or(|p| p < key), "patch order")?;
                prior = Some(key);
                let len = r.limit(RECORD)?;
                emit(&key)?;
                emit(&(len as u32).to_le_bytes())?;
                if len == 0 {
                    clear(&mut cache, id);
                    continue;
                }
                let mut out = Output::new(len);
                match r.byte()? {
                    0 => out.add(r.blob()?)?,
                    1 => dict.view(&mut r, id, &mut cache, &mut out)?,
                    _ => return Err("patch mode".into()),
                }
                emit(&out.finish()?)?;
            }
            require(local.offset <= SECTION as u64, "page expansion")?;
        }
        r.end()?;
        local.verify(page.digest)?;
    }
    all.verify(digest)?;
    for (i, l) in ledgers.iter().enumerate() {
        require(active(), "segment cancelled")?;
        if let Some(child) = ledgers.get(i + 1) {
            child.header.check_parent_body(&l.header, &l.pairs())?;
        } else {
            l.header.check_transactions(&l.pairs())?;
        }
    }
    Ok(ledgers)
}

#[test]
#[ignore = "run through tools/check_xrph.py with pinned independent sources"]
fn xrph_reference() {
    let root = std::env::var("XRPH_FIXTURES").unwrap();
    for (n, fixture) in [
        (
            109037289,
            include_str!("../../../../tests/fixtures/109037289.txt"),
        ),
        (
            109053423,
            include_str!("../../../../tests/fixtures/109053423.txt"),
        ),
    ] {
        let mut raw = std::fs::read(Path::new(&root).join(n.to_string())).unwrap();
        let s = Segment {
            first: n,
            count: 1,
            hash: sha(&raw),
            size: raw.len() as u64,
            offset: 0,
        };
        let mut bodies = unpack(&raw, &s, || true).unwrap();
        let body = bodies.pop().unwrap();
        let mut lines = fixture.lines();
        assert_eq!(
            body.header.wire_bytes().as_slice(),
            input::decode(lines.next().unwrap().split_whitespace().next().unwrap()).unwrap()
        );
        let rows = lines
            .map(|line| {
                let mut it = line.split_whitespace();
                (
                    input::decode(it.next().unwrap()).unwrap(),
                    input::decode(it.next().unwrap()).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        assert_eq!(body.rows, rows);
        assert!(unpack(&raw, &s, || false).is_err());
        raw[100] ^= 1;
        assert!(unpack(&raw, &s, || true).is_err());
    }
}

#[test]
fn frame_limits() {
    let mut encoded = zstd::bulk::compress(&[1; 1024], 1).unwrap();
    assert!(section(&encoded, 1023).is_err());
    assert_eq!(section(&encoded, 1024).unwrap(), vec![1; 1024]);
    encoded.push(0);
    assert!(section(&encoded, 1024).is_err());
    assert!(Cursor(&[128, 0]).var().is_err());
    assert!(Dict::parse(b"XHD2\0\0\x01\x09\0\x01\0\0", &[], &[]).is_err());
}

#[test]
#[ignore = "optional offline replay of the pinned 109058086 archive regression"]
fn public_archive_segment_109058086() {
    use super::archive::digest;
    let file = std::fs::File::open(std::env::var_os("XRPLA_SEGMENT").unwrap()).unwrap();
    let mut raw = Vec::new();
    file.take(73_571_202).read_to_end(&mut raw).unwrap();
    let segment = Segment {
        first: 109057141,
        count: 2259,
        hash: digest("421a7f929bfb7246b90c0bcd371ac4dd837dbc1eee947638db11febe74df3f5e").unwrap(),
        size: 73571201,
        offset: 0,
    };
    let start = Instant::now();
    let ledgers = unpack(&raw, &segment, || true).unwrap();
    assert_eq!(ledgers.len(), 2259);
    assert_eq!(ledgers.iter().map(|l| l.rows.len()).sum::<usize>(), 323844);
    let index = (109058086 - segment.first) as usize;
    assert_eq!(ledgers[index].header.sequence(), 109058086);
    let l = &ledgers[index];
    assert_eq!(l.rows.len(), 113);
    let mut h = Sha256::new();
    h.update(l.header.sequence().to_le_bytes());
    h.update(118u32.to_le_bytes());
    h.update(l.header.wire_bytes());
    h.update((l.rows.len() as u32).to_le_bytes());
    for (tx, meta) in &l.rows {
        for part in [tx, meta] {
            h.update((part.len() as u32).to_le_bytes());
            h.update(part);
        }
    }
    let actual: Hash = h.finalize().into();
    assert_eq!(
        actual,
        digest("ba6a78b3f3389ca4abe55087a0646e6dfe79b47aca471fab9986c5bf8145c808").unwrap()
    );
    eprintln!(
        "Verified {} ledgers in {:?}",
        ledgers.len(),
        start.elapsed()
    );
}

#[test]
fn large_atom_dictionary_supports_both_reference_forms() {
    // 2,083,596 atoms occurred in the segment covering ledger 109058086.
    let mut bytes = b"XHD2\x01\x01h\x01\x01v\x00".to_vec();
    let prefix = bytes.len();
    bytes.extend([140, 150, 127]);
    assert!(Dict::parse(&bytes, &[], &[]).is_err());
    bytes.resize(bytes.len() + 3 * 2_083_596, 0);
    bytes.extend([1, 1, 0]); // one shape containing field zero
    let dict = Dict::parse(&bytes, &[], &[]).unwrap();
    assert_eq!(dict.atoms.len(), 2_083_596);
    assert_eq!(std::mem::size_of::<Atom>(), 12);
    let mut out = Output::new(4);
    let mut cache = Cache::new();
    dict.node(&mut Cursor(&[0, 139, 150, 127]), &mut cache, &mut out, 0)
        .unwrap();
    dict.view(&mut Cursor(&[0, 1, 139, 150, 127]), 0, &mut cache, &mut out)
        .unwrap();
    assert_eq!(out.finish().unwrap(), b"hvhv");
    assert!(dict.atom(2_083_596, &mut Output::new(2)).is_err());
    bytes.truncate(prefix);
    bytes.extend([129, 146, 244, 1]); // 4,000,001
    assert_eq!(
        Dict::parse(&bytes, &[], &[]).err().unwrap().to_string(),
        "atom table limit"
    );
}

#[test]
fn canonical_budget_counts_index_and_streamed_patches() {
    let mut records = Records {
        offset: 503_197_883,
        ..Default::default()
    };
    records.start(109058086);
    records.add(&[0]).unwrap();
    records.offset = (512 << 20) - 13;
    records.add(&[0]).unwrap();
    assert!(records.add(&[0]).is_err());
    assert_eq!(EXPANDED, 384 << 20);
}
