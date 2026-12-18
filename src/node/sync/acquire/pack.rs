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

#[cfg(test)]
mod tests {
    use super::*;
    const CHILD: Hash = *b"0123456789abcdef0123456789abcdef";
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
