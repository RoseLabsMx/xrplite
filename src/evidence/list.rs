//! Signed publisher envelopes. Verify the original decoded payload before JSON decoding.
use super::{Error, Manifest, PublicKey, keys::hex, wire::MAX_MANIFEST};
use crate::object::{Object, present};
use base64::prelude::*;
use serde::{
    Deserialize, Deserializer,
    de::{self, SeqAccess, Visitor},
};
use std::{collections::BTreeSet, fmt, marker::PhantomData};

const MAX_ENVELOPE: usize = 1024 * 1024;
const MAX_BLOB: usize = 256 * 1024;

struct Rows<T, const LIMIT: usize>(Vec<T>);
impl<'de, T: Deserialize<'de>, const LIMIT: usize> Deserialize<'de> for Rows<T, LIMIT> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        struct Array<T, const N: usize>(PhantomData<T>);
        impl<'de, T: Deserialize<'de>, const N: usize> Visitor<'de> for Array<T, N> {
            type Value = Rows<T, N>;
            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a bounded array of objects")
            }
            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut rows = Vec::new();
                while let Some(Object(row)) = seq.next_element()? {
                    if rows.len() == N {
                        return Err(de::Error::custom("too many rows"));
                    }
                    rows.push(row);
                }
                Ok(Rows(rows))
            }
        }
        d.deserialize_seq(Array(PhantomData))
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    version: u32,
    manifest: &'a str,
    #[serde(default, deserialize_with = "present")]
    public_key: Option<&'a str>,
    #[serde(default, deserialize_with = "present")]
    blob: Option<&'a str>,
    #[serde(default, deserialize_with = "present")]
    signature: Option<&'a str>,
    #[serde(borrow, default, deserialize_with = "present")]
    blobs_v2: Option<Rows<Blob<'a>, 5>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Blob<'a> {
    blob: &'a str,
    signature: &'a str,
    #[serde(default, deserialize_with = "present")]
    manifest: Option<&'a str>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Payload<'a> {
    sequence: u32,
    expiration: u32,
    #[serde(default)]
    effective: u32,
    #[serde(borrow)]
    validators: Rows<Member<'a>, 256>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Member<'a> {
    validation_public_key: &'a str,
    manifest: &'a str,
}

fn decode(text: &str, limit: usize) -> Result<Vec<u8>, Error> {
    if text.len() > limit.div_ceil(3) * 4 {
        return Err(Error::Limit);
    }
    let bytes = BASE64_STANDARD.decode(text).map_err(|_| Error::Malformed)?;
    if bytes.len() > limit {
        return Err(Error::Limit);
    }
    Ok(bytes)
}

fn binding(text: &str, pin: PublicKey) -> Result<Manifest, Error> {
    let manifest = Manifest::verify(&decode(text, MAX_MANIFEST)?)?;
    if manifest.master() != pin {
        return Err(Error::Untrusted);
    }
    Ok(manifest)
}

/// A publisher-signed list with independently checked member manifests.
/// No assertion of freshness. Apply at a supplied observation time.
#[derive(Debug)]
pub struct SignedList {
    pub(super) authority: Manifest,
    sequence: u32,
    effective: u32,
    expiration: u32,
    pub(super) entries: Vec<Manifest>,
    pub(super) fingerprint: [u8; 32],
}

impl SignedList {
    pub const MAX_BYTES: usize = MAX_ENVELOPE;
    /// Accept a single v1 list or one through five ordered v2 blobs.
    pub fn verify(raw: &[u8], pin: PublicKey) -> Result<Vec<Self>, Error> {
        if raw.len() > MAX_ENVELOPE {
            return Err(Error::Limit);
        }
        let Object(env): Object<Envelope<'_>> =
            serde_json::from_slice(raw).map_err(|_| Error::Malformed)?;
        if let Some(text) = env.public_key
            && text.parse::<PublicKey>()? != pin
        {
            return Err(Error::Untrusted);
        }
        let blobs = match (env.version, env.blob, env.signature, env.blobs_v2) {
            (1, Some(blob), Some(signature), None) => vec![Blob {
                blob,
                signature,
                manifest: None,
            }],
            (2, None, None, Some(Rows(v))) if !v.is_empty() => v,
            (1 | 2, ..) => return Err(Error::Malformed),
            _ => return Err(Error::Unsupported),
        };
        let outer = binding(env.manifest, pin)?;
        outer.signer().ok_or(Error::Revoked)?;
        let mut lists = Vec::<Self>::new();
        for blob in blobs {
            let authority = match blob.manifest {
                Some(text) => binding(text, pin)?,
                None => outer.clone(),
            };
            let before = lists.last().map_or(&outer, |l| &l.authority);
            if authority.sequence() < before.sequence() {
                return Err(Error::Stale);
            }
            if authority.sequence() == before.sequence() && &authority != before {
                return Err(Error::Conflict);
            }
            let list = Self::check_blob(blob, authority)?;
            if let Some(prior) = lists.last()
                && (prior.sequence >= list.sequence || prior.effective >= list.effective)
            {
                return Err(Error::Conflict);
            }
            lists.push(list);
        }
        Ok(lists)
    }

    fn check_blob(blob: Blob<'_>, authority: Manifest) -> Result<Self, Error> {
        use sha2::{Digest, Sha256};
        let key = authority.signer().ok_or(Error::Revoked)?;
        let sig = hex(blob.signature, 72)?;
        let bytes = decode(blob.blob, MAX_BLOB)?;
        key.verify(&bytes, &sig, true)?;
        let Object(body): Object<Payload<'_>> =
            serde_json::from_slice(&bytes).map_err(|_| Error::Malformed)?;
        if body.sequence == 0
            || body.expiration <= body.effective
            || body.expiration > i32::MAX as u32
            || body.sequence > i32::MAX as u32
        {
            return Err(Error::Malformed);
        }
        let mut used = BTreeSet::from([authority.master(), key]);
        let mut entries = Vec::with_capacity(body.validators.0.len());
        for row in body.validators.0 {
            let member = binding(row.manifest, row.validation_public_key.parse()?)?;
            if !used.insert(member.master()) || member.signer().is_some_and(|s| !used.insert(s)) {
                return Err(Error::Conflict);
            }
            if member.signer().is_some_and(|s| !s.is_secp()) {
                return Err(Error::Unsupported);
            }
            entries.push(member);
        }
        Ok(Self {
            authority,
            entries,
            sequence: body.sequence,
            effective: body.effective,
            expiration: body.expiration,
            fingerprint: Sha256::digest(&bytes).into(),
        })
    }

    pub fn publisher(&self) -> PublicKey {
        self.authority.master()
    }
    pub fn sequence(&self) -> u32 {
        self.sequence
    }
    pub fn effective(&self) -> u32 {
        self.effective
    }
    pub fn expiration(&self) -> u32 {
        self.expiration
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn members(&self) -> &[Manifest] {
        &self.entries
    }
}
