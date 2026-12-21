//! Fetch-pack envelopes. Indexed objects are borrowed only during decoding.
use super::*;

pub(crate) fn query(child: &Hash) -> Vec<u8> {
    let mut buf = Vec::with_capacity(38);
    number(&mut buf, 1, 6);
    number(&mut buf, 2, 1);
    bytes(&mut buf, 4, child);
    buf
}

struct Object<'a> {
    seq: u32,
    hash: Hash,
    data: &'a [u8],
}
fn decode<'a>(raw: &'a [u8], child: &Hash, n: u32) -> Result<Vec<Object<'a>>> {
    require(raw.len() <= 8 * 1024 * 1024, "oversized pack")?;
    let msg = Fields::pack(raw)?;
    require(
        msg.num(1)? == Some(6)
            && msg.num(2)? == Some(0)
            && msg.get(4)? == child
            && !msg.many.is_empty(),
        "wrong fetch pack",
    )?;
    let mut objects = Vec::with_capacity(msg.many.len());
    let mut seen = BTreeSet::new();
    for obj in msg.many {
        let f = Fields::parse(obj, &[5], &[1, 4], 0)?;
        let seq = f.num(5)?.ok_or("missing object sequence")?;
        let hash: Hash = f.get(1)?.try_into()?;
        let data = f.get(4)?;
        require(
            seq > 0 && seq <= n && n - seq < 512 && seen.insert((seq, hash)),
            "invalid pack index",
        )?;
        require(
            data.len() > 4 && digest(b"", data) == hash,
            "bad object digest",
        )?;
        objects.push(Object { seq, hash, data });
    }
    Ok(objects)
}

use xrplite::LedgerHash;
pub(crate) struct Pack {
    pub bodies: Vec<Ledger>,
    pub state_bytes: u64,
    pub mixed: bool,
}
#[cfg(test)]
fn bodies(raw: &[u8], child: &Hash, n: u32, expected: LedgerHash) -> Result<Pack> {
    recover(raw, child, n, expected, |_| Err("missing branch".into()))
}
pub(crate) fn complete(
    raw: &[u8],
    child: &Hash,
    n: u32,
    expected: LedgerHash,
    session: &mut Session,
    allow: impl FnOnce() -> bool,
) -> Result<Pack> {
    recover(raw, child, n, expected, |ids| {
        require(allow(), "history preempted")?;
        Ok(request(session, 1, n, Some(*expected.as_bytes()), ids)?.1)
    })
}
fn recover(
    raw: &[u8],
    child: &Hash,
    n: u32,
    mut expected: LedgerHash,
    fetch: impl FnOnce(&[Id]) -> Result<Vec<Vec<u8>>>,
) -> Result<Pack> {
    let mut supplement = Some(fetch);
    let mut groups = BTreeMap::<u32, (Option<RawLedgerHeader>, Nodes)>::new();
    let mut state_bytes = 0;
    for Object { seq, hash, data } in decode(raw, child, n)? {
        let (prefix, payload) = data.split_at(4);
        let (header, nodes) = groups.entry(seq).or_default();
        let tag = match prefix {
            b"LWR\0" => {
                let h = RawLedgerHeader::try_from(payload)?;
                require(
                    h.sequence() == seq && header.replace(h).is_none(),
                    "ambiguous pack header",
                )?;
                continue;
            }
            b"MLN\0" => {
                state_bytes += data.len() as u64;
                continue;
            }
            b"MIN\0" if payload.len() == 512 => 2,
            b"SND\0" if payload.len() > 32 => 4,
            _ => return Err("bad pack prefix".into()),
        };
        // Node-store inners always contain all 16 hashes. Convert sparse
        // branches to canonical overlay encoding before ordinary traversal.
        let mut node = Vec::new();
        if tag == 2
            && payload
                .as_chunks::<32>()
                .0
                .iter()
                .filter(|v| **v != [0; 32])
                .count()
                < 12
        {
            for (slot, h) in payload.as_chunks::<32>().0.iter().enumerate() {
                if *h != [0; 32] {
                    node.extend(h);
                    node.push(slot as u8);
                }
            }
            node.push(3);
        } else {
            node.extend(payload);
            node.push(tag);
        }
        nodes.insert(hash, node);
    }
    let mut bodies = Vec::with_capacity(3);
    for (seq, (header, nodes)) in groups.into_iter().rev().take(3) {
        require(n - seq == bodies.len() as u32, "gap in pack")?;
        let h = header.ok_or("no pack header")?;
        h.check_hash(expected)?;
        expected = h.parent_hash();
        let body = rows_cached(h, None, nodes, 0, None, |ids| {
            require(seq == n, "incomplete suffix")?;
            supplement.take().ok_or("pack supplement limit")?(ids)
        });
        match body {
            Ok(body) => bodies.push(body),
            Err(_) if !bodies.is_empty() => break,
            Err(e) => return Err(e),
        }
    }
    require(!bodies.is_empty(), "empty pack")?;
    Ok(Pack {
        mixed: supplement.is_none(),
        bodies,
        state_bytes,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    const CHILD: Hash = *b"0123456789abcdef0123456789abcdef";

    fn object(raw: &mut Vec<u8>, seq: u32, data: &[u8]) -> Hash {
        let hash = digest(b"", data);
        let mut obj = vec![];
        bytes(&mut obj, 1, &hash);
        bytes(&mut obj, 4, data);
        number(&mut obj, 5, seq);
        bytes(raw, 6, &obj);
        hash
    }
    fn put_vl(buf: &mut Vec<u8>, data: &[u8]) {
        let n = data.len();
        if n <= 192 {
            buf.push(n as u8)
        } else if n <= 12480 {
            let v = n - 193;
            buf.extend([193 + (v >> 8) as u8, v as u8]);
        } else {
            let v = n - 12481;
            buf.extend([241 + (v >> 16) as u8, (v >> 8) as u8, v as u8]);
        }
        buf.extend(data);
    }
    fn tree(raw: &mut Vec<u8>, n: u32, depth: usize, pairs: &[(Hash, Hash)]) -> Hash {
        if depth > 0 && pairs.len() == 1 {
            return pairs[0].1;
        }
        let mut inner = b"MIN\0".to_vec();
        for i in 0..16 {
            let part: Vec<_> = pairs
                .iter()
                .copied()
                .filter(|(id, _)| (id[depth / 2] >> (4 * (1 - depth % 2))) & 15 == i)
                .collect();
            inner.extend(if part.is_empty() {
                [0; 32]
            } else {
                tree(raw, n, depth + 1, &part)
            });
        }
        object(raw, n, &inner)
    }
    // Independent model of xrpld getNodeFat with fat leaves. Start at
    // each root child. A single-child chain does not consume depth.
    fn delivered_leaves(keys: &[String], depth: u32) -> usize {
        fn visit(keys: &[&[u8]], depth: u32) -> usize {
            if keys.len() <= 1 {
                return keys.len();
            }
            let mut children = BTreeMap::<u8, Vec<&[u8]>>::new();
            for k in keys {
                children.entry(k[0]).or_default().push(&k[1..]);
            }
            let cost = u32::from(children.len() > 1);
            children
                .values()
                .map(|group| {
                    if group.len() == 1 {
                        1
                    } else if depth > cost {
                        visit(group, depth - cost)
                    } else {
                        0
                    }
                })
                .sum()
        }
        let mut roots = BTreeMap::<u8, Vec<&[u8]>>::new();
        for k in keys {
            roots
                .entry(k.as_bytes()[0])
                .or_default()
                .push(&k.as_bytes()[1..]);
        }
        roots.values().map(|g| visit(g, depth)).sum()
    }
    #[test]
    fn public_trees() {
        for (text, count) in [
            (include_str!("../../../../tests/fixtures/109037289.txt"), 83),
            (
                include_str!("../../../../tests/fixtures/109053423.txt"),
                189,
            ),
        ] {
            let mut lines = text.lines();
            let header =
                input::decode(lines.next().unwrap().split_whitespace().next().unwrap()).unwrap();
            let h = RawLedgerHeader::try_from(header.as_slice()).unwrap();
            let n = h.sequence();
            let mut r = query(&CHILD);
            r[3] = 0;
            let mut first = None;
            let mut pairs = vec![];
            let mut rows = vec![];
            for line in lines {
                let mut p = line.split_whitespace();
                let tx = input::decode(p.next().unwrap()).unwrap();
                let meta = input::decode(p.next().unwrap()).unwrap();
                let id = digest(b"TXN\0", &tx);
                if let Some(expected) = p.next() {
                    assert_eq!(id.as_slice(), input::decode(expected).unwrap());
                }
                let mut data = b"SND\0".to_vec();
                put_vl(&mut data, &tx);
                put_vl(&mut data, &meta);
                data.extend(id);
                let hash = object(&mut r, n, &data);
                if first.is_none() {
                    first = Some((r.len(), data));
                }
                pairs.push((id, hash));
                rows.push((tx, meta));
            }
            let keys: Vec<_> = pairs.iter().map(|(id, _)| hex(id)).collect();
            let ids = [child([0; 33], 0).unwrap()];
            assert_eq!(
                delivered_leaves(&keys, request_depth(1, &ids, false).unwrap()),
                if n == 109037289 { 83 } else { 185 }
            );
            assert_eq!(
                delivered_leaves(&keys, request_depth(1, &ids, true).unwrap()),
                count
            );
            object(&mut r, n, &[&b"LWR\0"[..], &header].concat());
            assert!(bodies(&r, &CHILD, n, h.hash()).is_err());
            assert_eq!(&tree(&mut r, n, 0, &pairs), h.transaction_root().as_bytes());
            object(&mut r, n, b"MLN\0ignored");
            let (end, leaf) = first.unwrap();
            let mut partial = r.clone();
            partial.drain(query(&CHILD).len()..end);
            let mixed = recover(&partial, &CHILD, n, h.hash(), |ids| {
                assert_eq!(ids.len(), 1);
                Ok(vec![[&leaf[4..], &[4]].concat()])
            })
            .unwrap();
            assert!(mixed.mixed);
            assert_eq!(mixed.bodies[0].rows.len(), count);
            let mut result = bodies(&r, &CHILD, n, h.hash()).unwrap();
            assert_eq!(result.state_bytes, 11);
            assert_eq!(result.bodies[0].rows.len(), count);
            rows.sort();
            result.bodies[0].rows.sort();
            assert_eq!(rows, result.bodies[0].rows);
            assert!(bodies(&r, &CHILD, n, h.parent_hash()).is_err());
        }
    }
    #[test]
    fn empty_chain() {
        let mut r = query(&CHILD);
        r[3] = 0;
        let mut parent = [0; 32];
        for n in 1u32..=4 {
            let mut data = vec![0; 122];
            data[..4].copy_from_slice(b"LWR\0");
            data[4..8].copy_from_slice(&n.to_be_bytes());
            data[16..48].copy_from_slice(&parent);
            parent = object(&mut r, n, &data);
            if n == 4 {
                let hash = RawLedgerHeader::try_from(&data[4..]).unwrap().hash();
                assert_eq!(bodies(&r, &CHILD, 4, hash).unwrap().bodies.len(), 3);
            }
        }
    }
    #[test]
    fn envelope() {
        assert_eq!(query(&CHILD),b"\x08\x06\x10\x01\x22\x20\x30\x31\x32\x33\x34\x35\x36\x37\x38\x39abcdef0123456789abcdef");
        let mut r = query(&CHILD);
        r[3] = 0;
        let data = b"MLN\0unused";
        let mut obj = vec![];
        bytes(&mut obj, 1, &digest(b"", data));
        bytes(&mut obj, 4, data);
        number(&mut obj, 5, 3);
        bytes(&mut r, 6, &obj);
        let result = decode(&r, &CHILD, 3).unwrap();
        assert_eq!(result[0].seq, 3);
        assert_eq!(result[0].hash, digest(b"", data));
        assert_eq!(result[0].data, data);
        for i in 0..r.len() {
            assert!(decode(&r[..i], &CHILD, 3).is_err());
        }
        assert!(decode(&r, &[1; 32], 3).is_err());
        assert!(decode(&r, &CHILD, 2).is_err());
        for tail in [&[8, 6][..], &[0x32, 0xff, 0], &[0x80], &[0x38, 0]] {
            assert!(decode(&[r.as_slice(), tail].concat(), &CHILD, 3).is_err());
        }
        bytes(&mut r, 6, &obj);
        assert!(decode(&r, &CHILD, 3).is_err());
    }
}
