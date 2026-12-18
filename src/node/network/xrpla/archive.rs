//! Authenticated archive transport metadata. Only the child can authorize a fill.
use crate::*;
use ed25519_dalek::{Signature, VerifyingKey};
use serde::Deserialize;
use sha2::Sha256;
pub(super) type Hash = [u8; 32];
pub(super) fn sha(data: &[u8]) -> Hash {
    Sha256::digest(data).into()
}
pub(super) fn digest(s: &str) -> Result<Hash> {
    require(s.len() == 64, "archive digest size")?;
    Ok(input::decode(s)?.try_into().map_err(|_| "archive digest")?)
}
#[derive(Deserialize)]
pub(super) struct Pointer {
    pub generation: u64,
    pub object: String,
    pub sha256: String,
}
#[derive(Deserialize)]
pub(super) struct Range {
    kind: String,
    pub first: u32,
    pub last: u32,
    pub object: String,
    pub size: u64,
    sha256: String,
    directory_sha256: String,
    parent_hash: String,
    last_hash: String,
    transactions: u64,
    segments: u32,
}
#[derive(Deserialize)]
struct Tip {
    seq: u32,
    ledger_hash: String,
}
#[derive(Deserialize)]
struct Tail {
    ranges: Vec<Range>,
    tip: Tip,
}
#[derive(Deserialize)]
struct Codec {
    format: String,
    hash_recipes: u32,
}
#[derive(Deserialize)]
pub(super) struct Catalog {
    format: String,
    pub generation: u64,
    network_id: u32,
    codec: Codec,
    tip: Option<Tip>,
    first: u32,
    ranges: Vec<Range>,
    tail: Option<Tail>,
}
impl Pointer {
    pub fn parse(data: &[u8]) -> Result<Self> {
        require(data.len() <= 4096, "pointer size")?;
        let p: Self = serde_json::from_slice(data)?;
        require(
            p.object == format!("catalog/{:08}.json", p.generation),
            "catalog pointer",
        )?;
        digest(&p.sha256)?;
        Ok(p)
    }
    pub fn verify(
        &self,
        raw: &[u8],
        sig: &[u8],
        key: &Hash,
        previous: Option<(u64, Hash)>,
    ) -> Result<Catalog> {
        require(
            raw.len() <= 4 << 20 && sha(raw) == digest(&self.sha256)?,
            "catalog digest",
        )?;
        VerifyingKey::from_bytes(key)?.verify_strict(raw, &Signature::from_slice(sig)?)?;
        if let Some((generation, hash)) = previous {
            require(
                self.generation > generation || (self.generation == generation && sha(raw) == hash),
                "catalog rollback",
            )?;
        }
        let mut c: Catalog = serde_json::from_slice(raw)?;
        require(
            c.format == "xrpla-catalog-v1"
                && c.network_id == 0
                && c.generation == self.generation
                && c.codec.format == "xrph-v2"
                && c.codec.hash_recipes == 10,
            "unsupported catalog",
        )?;
        require(
            match (c.ranges.last(), &c.tip) {
                (None, None) => true,
                (Some(r), Some(t)) => r.last == t.seq && r.last_hash == t.ledger_hash,
                _ => false,
            },
            "catalog tip",
        )?;
        let main = c.ranges.len();
        if let Some(tail) = c.tail.take() {
            c.ranges.extend(tail.ranges);
            require(
                c.ranges
                    .last()
                    .is_some_and(|r| r.last == tail.tip.seq && r.last_hash == tail.tip.ledger_hash),
                "fragment tip",
            )?;
        }
        require((1..=8192).contains(&c.ranges.len()), "range count")?;
        require(c.ranges[0].first == c.first, "catalog first")?;
        for (i, r) in c.ranges.iter().enumerate() {
            require(
                r.first > 0
                    && r.first <= r.last
                    && r.last < u32::MAX
                    && (1..=65536).contains(&r.segments)
                    && if i < main {
                        matches!(r.kind.as_str(), "bundle" | "piece")
                    } else {
                        r.kind == "fragment"
                    },
                "archive range",
            )?;
            require(
                r.object.len() <= 512
                    && r.object.ends_with(".xrpp")
                    && r.object.split('/').all(|part| {
                        !matches!(part, "" | "." | "..")
                            && part.bytes().all(|b| {
                                b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b'_')
                            })
                    }),
                "unsafe archive path",
            )?;
            for key in [&r.parent_hash, &r.last_hash, &r.sha256, &r.directory_sha256] {
                digest(key)?;
            }
            if i > 0 {
                let prior = &c.ranges[i - 1];
                require(
                    prior.last + 1 == r.first && prior.last_hash == r.parent_hash,
                    "catalog gap",
                )?;
            }
        }
        Ok(c)
    }
}
impl Catalog {
    pub(super) fn bounds(&self) -> Option<(u32, u32)> {
        Some((self.first, self.ranges.last()?.last))
    }
    pub fn covering(&self, n: u32) -> Option<&Range> {
        self.ranges
            .get(self.ranges.partition_point(|r| r.last < n))
            .filter(|r| r.first <= n)
    }
}

pub(super) struct Cursor<'a>(pub &'a [u8]);
impl<'a> Cursor<'a> {
    pub fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(n).ok_or("short archive record")?;
        self.0 = rest;
        Ok(data)
    }
    pub fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub fn u32(&mut self) -> Result<u32> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into()?))
    }
    fn u64(&mut self) -> Result<u64> {
        Ok(u64::from_le_bytes(self.take(8)?.try_into()?))
    }
    pub fn end(self) -> Result<()> {
        require(self.0.is_empty(), "archive trailing bytes")
    }
}
#[derive(Clone)]
pub(super) struct Segment {
    pub first: u32,
    pub count: u32,
    pub offset: u64,
    pub size: u64,
    pub hash: Hash,
}
impl Range {
    pub fn directory_len(&self) -> u64 {
        140 + 56 * u64::from(self.segments)
    }
    pub fn directory(&self, raw: &[u8]) -> Result<Vec<Segment>> {
        require(
            raw.len() as u64 == self.directory_len() && sha(raw) == digest(&self.directory_sha256)?,
            "directory digest",
        )?;
        let mut c = Cursor(raw);
        require(
            c.take(6)? == b"XRPP\x01\0"
                && c.byte()? == u8::from(self.kind == "bundle")
                && c.byte()? == 0
                && c.u32()? == self.first
                && c.u32()? == self.last
                && c.u32()? == self.segments
                && c.take(32)? == digest(&self.parent_hash)?
                && c.take(32)? == digest(&self.last_hash)?
                && c.u64()? == self.transactions,
            "directory mismatch",
        )?;
        let (mut seq, mut pos) = (self.first, self.directory_len());
        let mut entries = Vec::new();
        for _ in 0..self.segments {
            let s = Segment {
                first: c.u32()?,
                count: c.u32()?,
                offset: c.u64()?,
                size: c.u64()?,
                hash: c.take(32)?.try_into()?,
            };
            require(
                s.first == seq
                    && s.offset == pos
                    && (1..=4096).contains(&s.count)
                    && (1..=512 << 20).contains(&s.size),
                "segment bounds",
            )?;
            seq = seq
                .checked_add(s.count)
                .ok_or("segment sequence overflow")?;
            pos = pos.checked_add(s.size).ok_or("segment offset overflow")?;
            entries.push(s);
        }
        require(
            self.last.checked_add(1) == Some(seq)
                && c.u64()? == pos
                && pos
                    .checked_add(c.u64()?)
                    .and_then(|end| end.checked_add(32))
                    == Some(self.size),
            "index bounds",
        )?;
        c.take(32)?;
        c.end()?;
        Ok(entries)
    }
}
#[test]
fn pinned_generation() {
    use ed25519_dalek::{Signer, SigningKey};
    let signing = SigningKey::from_bytes(&[7; 32]);
    let key = signing.verifying_key().to_bytes();
    let h = "00".repeat(32);
    let raw=serde_json::to_vec(&serde_json::json!({"generation":2,"format":"xrpla-catalog-v1","network_id":0,"first":1,"tip":{"seq":7,"ledger_hash":h},
        "codec":{"format":"xrph-v2","hash_recipes":10},"ranges":[{"kind":"piece","object":"pieces/a.xrpp","first":1,"last":7,
        "size":1000,"segments":1,"sha256":h,"directory_sha256":h,"last_hash":h,"parent_hash":h,"transactions":0}]})).unwrap();
    let p = Pointer {
        generation: 2,
        sha256: hex(&sha(&raw)),
        object: "catalog/00000002.json".into(),
    };
    let sig = signing.sign(&raw).to_bytes();
    assert!(
        p.verify(&raw, &sig, &key, None)
            .unwrap()
            .covering(7)
            .is_some()
    );
    assert!(p.verify(&raw, &sig, &key, Some((3, [0; 32]))).is_err());
    assert!(p.verify(&raw, &[0; 64], &key, None).is_err());
    assert!(p.verify(&raw, &sig, &key, Some((2, [0; 32]))).is_err());
}
