//! Only the two pinned signing templates. No general STObject deserializer.
use super::{Error, PublicKey};
use crate::LedgerHash;

const FULL: u32 = 1;
const LOW_S: u32 = 0x8000_0000;
const MAX_VALIDATION: usize = 16 * 1024;
pub(super) const MAX_MANIFEST: usize = 358;

fn take<'a>(bytes: &mut &'a [u8], n: usize) -> Result<&'a [u8], Error> {
    bytes.split_off(..n).ok_or(Error::Malformed)
}

fn byte(bytes: &mut &[u8]) -> Result<u8, Error> {
    bytes.split_off_first().copied().ok_or(Error::Malformed)
}

fn number(bytes: &mut &[u8]) -> Result<u32, Error> {
    Ok(u32::from_be_bytes(
        take(bytes, 4)?.try_into().map_err(|_| Error::Malformed)?,
    ))
}

fn component(bytes: &mut &[u8], n: u8) -> Result<u8, Error> {
    if n != 0 {
        return Ok(n);
    }
    let extended = byte(bytes)?;
    if extended < 16 {
        return Err(Error::Malformed);
    }
    Ok(extended)
}

fn vl<'a>(bytes: &mut &'a [u8]) -> Result<&'a [u8], Error> {
    let first = usize::from(byte(bytes)?);
    let n = match first {
        0..=192 => first,
        193..=240 => 193 + (first - 193) * 256 + usize::from(byte(bytes)?),
        241..=254 => {
            12481
                + (first - 241) * 65536
                + usize::from(byte(bytes)?) * 256
                + usize::from(byte(bytes)?)
        }
        _ => return Err(Error::Malformed),
    };
    take(bytes, n)
}

fn domain(value: &[u8]) -> bool {
    let mut parts = value.rsplitn(2, |&c| c == b'.');
    let (Some(tld), Some(labels)) = (parts.next(), parts.next()) else {
        return false;
    };
    (4..=128).contains(&value.len())
        && (2..=63).contains(&tld.len())
        && tld.iter().all(u8::is_ascii_alphabetic)
        && labels.split(|&c| c == b'.').all(|part| {
            (1..=63).contains(&part.len())
                && !part.starts_with(b"-")
                && !part.ends_with(b"-")
                && part.iter().all(|b| b.is_ascii_alphanumeric() || *b == b'-')
        })
}

#[derive(Default)]
struct Fields<'a> {
    sequence: Option<u32>,
    flags: Option<u32>,
    time: Option<u32>,
    hash: Option<LedgerHash>,
    master: Option<&'a [u8]>,
    signer: Option<&'a [u8]>,
    signature: Option<&'a [u8]>,
    master_signature: Option<&'a [u8]>,
    signed: Vec<u8>,
}

#[derive(Clone, Copy)]
enum Template {
    Validation,
    Manifest,
}

fn parse(mut bytes: &[u8], template: Template) -> Result<Fields<'_>, Error> {
    use Template::*;
    let (limit, tag) = match template {
        Validation => (MAX_VALIDATION, b"VAL\0"),
        Manifest => (MAX_MANIFEST, b"MAN\0"),
    };
    if bytes.len() > limit {
        return Err(Error::Limit);
    }
    let mut f = Fields::default();
    f.signed.reserve_exact(4 + bytes.len());
    f.signed.extend_from_slice(tag);
    let mut previous = (0, 0);
    while !bytes.is_empty() {
        let start = bytes;
        let header = byte(&mut bytes)?;
        let id = (
            component(&mut bytes, header >> 4)?,
            component(&mut bytes, header & 15)?,
        );
        if id <= previous {
            return Err(Error::Malformed);
        }
        previous = id;
        // Copy only recognized signing fields, including fields after Signature.
        match (template, id) {
            (Manifest, (1, 16)) => return Err(Error::Unsupported), // version 0 must be omitted
            (Manifest, (2, 4)) | (Validation, (2, 6)) => f.sequence = Some(number(&mut bytes)?),
            (Manifest, (7, 1)) => f.master = Some(vl(&mut bytes)?),
            (Manifest, (7, 7)) => {
                if !domain(vl(&mut bytes)?) {
                    return Err(Error::Malformed);
                }
            }
            (Manifest, (7, 18)) => {
                f.master_signature = Some(vl(&mut bytes)?);
                continue;
            }
            (_, (7, 3)) => f.signer = Some(vl(&mut bytes)?),
            (_, (7, 6)) => {
                f.signature = Some(vl(&mut bytes)?);
                continue;
            }
            (Validation, (2, 2)) => f.flags = Some(number(&mut bytes)?),
            (Validation, (2, 9)) => f.time = Some(number(&mut bytes)?),
            (Validation, (2, 7 | 24 | 31 | 32 | 81..=83)) => {
                take(&mut bytes, 4)?;
            }
            (Validation, (3, 5 | 11)) => {
                take(&mut bytes, 8)?;
            }
            (Validation, (3, 10)) => {
                if take(&mut bytes, 8)? == [0; 8] {
                    return Err(Error::Malformed);
                }
            }
            (Validation, (5, 1)) => {
                f.hash = Some(LedgerHash(
                    take(&mut bytes, 32)?
                        .try_into()
                        .map_err(|_| Error::Malformed)?,
                ))
            }
            (Validation, (5, 23 | 25)) => {
                take(&mut bytes, 32)?;
            }
            (Validation, (6, 22..=24)) => {
                // Only nonnegative native drops. Do not guess the length of other assets.
                if take(&mut bytes, 8)?[0] & 0xe0 != 0x40 {
                    return Err(Error::Unsupported);
                }
            }
            (Validation, (19, 3)) => {
                if !vl(&mut bytes)?.len().is_multiple_of(32) {
                    return Err(Error::Malformed);
                }
            }
            _ => return Err(Error::Unsupported),
        }
        f.signed
            .extend_from_slice(&start[..start.len() - bytes.len()]);
    }
    Ok(f)
}

/// A valid signature, with no statement about the signer's authority.
#[derive(Clone, Debug)]
pub struct Validation {
    sequence: u32,
    hash: LedgerHash,
    time: u32,
    full: bool,
    signer: PublicKey,
}

impl Validation {
    pub const MAX_BYTES: usize = MAX_VALIDATION;
    pub fn verify(raw: &[u8]) -> Result<Self, Error> {
        let f = parse(raw, Template::Validation)?;
        let flags = f.flags.ok_or(Error::Malformed)?;
        if flags & !(LOW_S | FULL) != 0 {
            return Err(Error::Unsupported);
        }
        let signer = PublicKey::try_from(f.signer.ok_or(Error::Malformed)?)?;
        if !signer.is_secp() {
            return Err(Error::InvalidKey);
        }
        let vote = Self {
            signer,
            sequence: f.sequence.ok_or(Error::Malformed)?,
            hash: f.hash.ok_or(Error::Malformed)?,
            time: f.time.ok_or(Error::Malformed)?,
            full: flags & FULL != 0,
        };
        signer.verify(
            &f.signed,
            f.signature.ok_or(Error::Malformed)?,
            flags & LOW_S != 0,
        )?;
        Ok(vote)
    }
    pub fn sequence(&self) -> u32 {
        self.sequence
    }
    pub fn signer(&self) -> PublicKey {
        self.signer
    }
    pub fn ledger_hash(&self) -> LedgerHash {
        self.hash
    }
    pub fn signing_time(&self) -> u32 {
        self.time
    }
    pub fn is_full(&self) -> bool {
        self.full
    }
    /// Pinned live clock check only. A zero seen time means unknown.
    pub fn current(&self, now: u32, seen: u32) -> bool {
        let now = i64::from(now);
        let sign = i64::from(self.time);
        sign > now - 180 && sign < now + 300 && i64::from(seen) < now + 180
    }
}

/// Master-signed binding. Identity includes the signed domain, excluding signatures.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Manifest {
    sequence: u32,
    master: PublicKey,
    signer: Option<PublicKey>,
    signed: Vec<u8>,
}

impl Manifest {
    pub const MAX_BYTES: usize = MAX_MANIFEST;
    pub fn verify(raw: &[u8]) -> Result<Self, Error> {
        let f = parse(raw, Template::Manifest)?;
        let sequence = f.sequence.ok_or(Error::Malformed)?;
        let master = PublicKey::try_from(f.master.ok_or(Error::Malformed)?)?;
        let signer = match (sequence, f.signer, f.signature) {
            (u32::MAX, None, None) => None,
            (u32::MAX, _, _) => return Err(Error::Malformed),
            (_, Some(bytes), Some(sig)) => {
                let delegate = PublicKey::try_from(bytes)?;
                if master == delegate {
                    return Err(Error::InvalidKey);
                }
                delegate.verify(&f.signed, sig, true)?;
                Some(delegate)
            }
            _ => return Err(Error::Malformed),
        };
        master.verify(&f.signed, f.master_signature.ok_or(Error::Malformed)?, true)?;
        Ok(Self {
            sequence,
            master,
            signer,
            signed: f.signed,
        })
    }
    pub fn master(&self) -> PublicKey {
        self.master
    }
    pub fn signer(&self) -> Option<PublicKey> {
        self.signer
    }
    pub fn sequence(&self) -> u32 {
        self.sequence
    }
}
