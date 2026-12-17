//! Two fixed singleton keys in the parent's account-state SHAMap.
use super::{Error, ReviewedAmendments};
use crate::{RawLedgerHeader, digest::sha512_half, evidence::PublicKey};
use sha2::{Digest, Sha256, Sha512};
use std::collections::BTreeSet;

type Hash = [u8; 32];
const MAX_OBJECT: usize = 65536;
const MAX_DISABLED: usize = 256;

/// Each path contains complete wire nodes in leaf-to-root order.
/// For an empty slot, the first node is its containing inner node.
#[derive(Clone, Copy)]
pub struct ParentProofs<'a> {
    pub negative_unl: &'a [&'a [u8]],
    pub amendments: &'a [&'a [u8]],
}

fn index(namespace: [u8; 2]) -> Hash {
    let mut key = [0; 32];
    key.copy_from_slice(&Sha512::digest(namespace)[..32]);
    key
}

// Called only for depths below the 64-nibble key length.
fn branch(key: &Hash, depth: usize) -> usize {
    let byte = key[depth / 2];
    usize::from(if depth.is_multiple_of(2) {
        byte >> 4
    } else {
        byte & 15
    })
}

/// Expand one canonical inner node without authenticating its commitment.
pub fn expand(tag: u8, data: &[u8]) -> Result<[u8; 512], Error> {
    let mut slots = [0; 512];
    match tag {
        2 if data.len() == 512 => {
            let (children, _) = data.as_chunks::<32>();
            if children.iter().filter(|h| **h != [0; 32]).count() < 12 {
                return Err(Error::InvalidProof);
            }
            slots.copy_from_slice(data);
        }
        3 if !data.is_empty() && data.len().is_multiple_of(33) && data.len() < 12 * 33 => {
            let mut next = 0;
            for item in data.as_chunks::<33>().0 {
                let i = usize::from(item[32]);
                if i < next || i >= 16 || item[..32] == [0; 32] {
                    return Err(Error::InvalidProof);
                }
                slots[32 * i..32 * (i + 1)].copy_from_slice(&item[..32]);
                next = i + 1;
            }
        }
        _ => return Err(Error::InvalidProof),
    }
    Ok(slots)
}

/// Verify exact membership or exclusion relative to the supplied state root.
/// The caller must authenticate the header independently.
pub fn lookup<'a>(
    mut expected: Hash,
    key: &Hash,
    path: &[&'a [u8]],
) -> Result<Option<&'a [u8]>, Error> {
    if path.is_empty() {
        return Err(Error::MissingProof);
    }
    if path.len() > 65 || path.iter().any(|node| node.len() > MAX_OBJECT + 33) {
        return Err(Error::Limit);
    }
    for (depth, node) in path.iter().rev().enumerate() {
        let last = depth + 1 == path.len();
        let (&tag, data) = node.split_last().ok_or(Error::InvalidProof)?;
        if tag == 1 {
            if depth == 0
                || !last
                || data.len() < 12 + 32
                || sha512_half(b"MLN\0", &[data]) != expected
            {
                return Err(Error::InvalidProof);
            }
            let (value, raw) = data.split_at(data.len() - 32);
            let found: &Hash = raw.try_into().map_err(|_| Error::InvalidProof)?;
            // A different leaf proves exclusion only in the queried subtree.
            if *found == [0; 32] || (0..depth).any(|i| branch(found, i) != branch(key, i)) {
                return Err(Error::InvalidProof);
            }
            return Ok((key == found).then_some(value));
        }
        if depth >= 64 {
            return Err(Error::InvalidProof);
        }
        let slots = expand(tag, data)?;
        if sha512_half(b"MIN\0", &[&slots]) != expected {
            return Err(Error::InvalidProof);
        }
        let offset = 32 * branch(key, depth);
        expected.copy_from_slice(&slots[offset..offset + 32]);
        if expected == [0; 32] {
            return if last {
                Ok(None)
            } else {
                Err(Error::InvalidProof)
            };
        }
    }
    Err(Error::MissingProof)
}

fn take_key(data: &mut &[u8]) -> Result<PublicKey, Error> {
    let raw = data.strip_prefix(&[33]).ok_or(Error::NegativeUnl)?;
    let (key, rest) = raw.split_at_checked(33).ok_or(Error::NegativeUnl)?;
    *data = rest;
    PublicKey::try_from(key).map_err(|_| Error::NegativeUnl)
}

fn disabled(data: &[u8], key: &Hash, sequence: u32) -> Result<BTreeSet<PublicKey>, Error> {
    let bad = Error::NegativeUnl;
    let mut data = data
        .strip_prefix(&[0x11, 0, 0x4e, 0x22, 0, 0, 0, 0])
        .ok_or(bad)?;
    // PreviousTxnLgrSeq, PreviousTxnID and the optional common LedgerIndex.
    for (field, len) in [(0x25, 4), (0x55, 32), (0x56, 32)] {
        if let Some(rest) = data.strip_prefix(&[field]) {
            let (value, rest) = rest.split_at_checked(len).ok_or(bad)?;
            if field == 0x56 && value != key {
                return Err(bad);
            }
            data = rest;
        }
    }
    // Scheduled changes are typed fields but do not modify the active set.
    for field in [20, 21] {
        if let Some(rest) = data.strip_prefix(&[0x70, field]) {
            data = rest;
            take_key(&mut data)?;
        }
    }
    let mut active = BTreeSet::new();
    if data.is_empty() {
        return Ok(active);
    }
    data = data.strip_prefix(&[0xf0, 17]).ok_or(bad)?;
    while data != [0xf1] {
        if active.len() >= MAX_DISABLED {
            return Err(Error::Limit);
        }
        let rest = data.strip_prefix(&[0xe0, 19, 0x20, 26]).ok_or(bad)?;
        let (first, rest) = rest.split_at_checked(4).ok_or(bad)?;
        let first = u32::from_be_bytes(first.try_into().map_err(|_| bad)?);
        data = rest.strip_prefix(&[0x71]).ok_or(bad)?;
        if first == 0 || first > sequence || !active.insert(take_key(&mut data)?) {
            return Err(bad);
        }
        data = data.strip_prefix(&[0xe1]).ok_or(bad)?;
    }
    Ok(active)
}

/// Key presence relative to a supplied state root only. No rule interpretation.
#[derive(Debug, Eq, PartialEq)]
pub struct UnanchoredPresence {
    pub negative_unl: bool,
    pub amendments: bool,
}

impl ParentProofs<'_> {
    /// Compare both wire paths to a raw header without authenticating the
    /// parent, interpreting either object or changing an observer.
    pub fn compare(self, parent: &RawLedgerHeader) -> Result<UnanchoredPresence, Error> {
        let root = parent.state_root();
        Ok(UnanchoredPresence {
            negative_unl: lookup(root, &index(*b"\0N"), self.negative_unl)?.is_some(),
            amendments: lookup(root, &index(*b"\0f"), self.amendments)?.is_some(),
        })
    }

    /// Compare the rules object with a supplied root for independent review.
    /// Never select this result as the review policy automatically.
    pub fn rules_digest(&self, parent: &RawLedgerHeader) -> Result<ReviewedAmendments, Error> {
        Ok(
            match lookup(parent.state_root(), &index(*b"\0f"), self.amendments)? {
                Some(data) => ReviewedAmendments::ObjectSha256(Sha256::digest(data).into()),
                None => ReviewedAmendments::Absent,
            },
        )
    }

    /// Verify current-network policy objects under a supplied parent root.
    /// Local observations only. Caller must independently authenticate the chain.
    pub fn registry(self, parent: &RawLedgerHeader) -> Result<BTreeSet<PublicKey>, Error> {
        Ok(self.registry_and_rules(parent)?.0)
    }

    /// Return both authenticated objects so successive decisions can detect rollback.
    pub fn registry_and_rules(
        self,
        parent: &RawLedgerHeader,
    ) -> Result<(BTreeSet<PublicKey>, crate::protocol::Rules), Error> {
        let root = parent.state_root();
        let raw = lookup(root, &index(*b"\0f"), self.amendments)?.ok_or(Error::Rules)?;
        if !raw.starts_with(&[0x11, 0, 0x66, 0x22, 0, 0, 0, 0]) {
            return Err(Error::Rules);
        }
        let rules = crate::protocol::Rules::from_entry(raw).map_err(|_| Error::Rules)?;
        let key = index(*b"\0N");
        let excluded = match lookup(root, &key, self.negative_unl)? {
            Some(value) => disabled(value, &key, parent.sequence())?,
            None => BTreeSet::new(),
        };
        Ok((excluded, rules))
    }

    /// Verify both paths against this supplied header and an independent
    /// rules pin. The caller must separately authenticate the header.
    pub fn check(
        self,
        parent: &RawLedgerHeader,
        reviewed: ReviewedAmendments,
    ) -> Result<BTreeSet<PublicKey>, Error> {
        let root = parent.state_root();
        let rules = lookup(root, &index(*b"\0f"), self.amendments)?;
        match (reviewed, rules) {
            (ReviewedAmendments::Absent, None) => {}
            (ReviewedAmendments::ObjectSha256(pin), Some(data))
                if data.starts_with(&[0x11, 0, 0x66, 0x22, 0, 0, 0, 0])
                    && Sha256::digest(data)[..] == pin => {}
            _ => return Err(Error::Rules),
        }
        let key = index(*b"\0N");
        match lookup(root, &key, self.negative_unl)? {
            Some(data) => disabled(data, &key, parent.sequence()),
            None => Ok(BTreeSet::new()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::digest::parse_hex;

    #[test]
    fn xrpld_full_root_and_maximum_depth() {
        let root =
            parse_hex("e480ecefb17b7c2766bbe8a62ba379e0fc7a0855e3831129ea6f45571c161e46").unwrap();
        let nodes = include_str!("../../tests/fixtures/state-path.hex")
            .lines()
            .map(|s| {
                (0..s.len())
                    .step_by(2)
                    .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>();
        let path = nodes.iter().map(Vec::as_slice).collect::<Vec<_>>();
        let mut key = [0; 32];
        key[31] = 1;
        assert_eq!(lookup(root, &key, &path), Ok(Some([1; 12].as_slice())));
        for start in 1..path.len() {
            assert!(lookup(root, &key, &path[start..]).is_err());
        }
        key[31] = 2;
        assert_eq!(lookup(root, &key, &path), Err(Error::InvalidProof));
        key[31] = 3;
        assert_eq!(lookup(root, &key, &path[1..]), Ok(None));
        assert_eq!(lookup(root, &key, &path), Err(Error::InvalidProof));
        // A real digest with the fixture leaf misplaced in root slot 1.
        let bad =
            parse_hex("4face2c56b4dabdff317a9c826b2871b67af722b24eaecf073a652fff7f1b842").unwrap();
        let mut inner = path[1][..33].to_vec();
        inner.push(3);
        key[0] = 0x10;
        assert_eq!(
            lookup(bad, &key, &[path[0], &inner]),
            Err(Error::InvalidProof)
        );
    }

    #[test]
    fn noncanonical_wire_and_object_encodings() {
        let mut pair = [1; 66];
        for (left, right) in [(0, 0), (3, 1), (1, 16)] {
            pair[32] = left;
            pair[65] = right;
            assert!(expand(3, &pair).is_err());
        }
        for (tag, raw) in [
            (3, &[0; 33][..]),
            (2, &[0; 512]),
            (3, &[1; 32]),
            (3, &[1; 396]),
            (4, &[1; 512]),
        ] {
            assert!(expand(tag, raw).is_err());
        }
        let mut raw = vec![0x11, 0, 0x4e, 0x22, 0, 0, 0, 0, 0x25, 0, 0, 0, 1, 0x55];
        raw.extend([1; 32]);
        raw.push(0x56);
        raw.extend([2; 32]);
        assert!(disabled(&raw, &[2; 32], 41).unwrap().is_empty());
        assert!(disabled(&raw, &[3; 32], 41).is_err());
        for suffix in [
            &[0xf0, 17][..],
            &[0xf0, 17, 0xf1, 0],
            &[0x70, 20, 32],
            &[0x25, 0, 0, 0, 1],
        ] {
            assert!(disabled(&[raw.as_slice(), suffix].concat(), &[2; 32], 41).is_err());
        }
    }
}
