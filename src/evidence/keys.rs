use super::Error;
use ed25519_dalek::VerifyingKey;
use secp256k1::{Message, Secp256k1, ecdsa::Signature};
use std::{fmt, str::FromStr};

/// Canonical compressed secp256k1 or ED-prefixed Ed25519 public key.
#[derive(Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Debug)]
pub struct PublicKey([u8; 33]);

pub(super) fn hex(text: &str, max: usize) -> Result<Vec<u8>, Error> {
    if text.is_empty()
        || text.len() > 2 * max
        || !text.len().is_multiple_of(2)
        || !text.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Error::Malformed);
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| Error::Malformed))
        .collect()
}

impl FromStr for PublicKey {
    type Err = Error;
    fn from_str(text: &str) -> Result<Self, Error> {
        Self::try_from(hex(text, 33)?.as_slice())
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for b in self.0 {
            write!(f, "{b:02X}")?;
        }
        Ok(())
    }
}

impl TryFrom<&[u8]> for PublicKey {
    type Error = Error;
    fn try_from(raw: &[u8]) -> Result<Self, Error> {
        let key = Self(raw.try_into().map_err(|_| Error::InvalidKey)?);
        match key.0[0] {
            2 | 3 => {
                key.secp()?;
            }
            0xed => {
                let ed = key.ed()?;
                let point = ed.to_edwards();
                if ed.is_weak()
                    || !point.is_torsion_free()
                    || point.compress().as_bytes() != ed.as_bytes()
                {
                    return Err(Error::InvalidKey);
                }
            }
            _ => return Err(Error::InvalidKey),
        }
        Ok(key)
    }
}

impl PublicKey {
    fn ed(&self) -> Result<VerifyingKey, Error> {
        VerifyingKey::from_bytes(self.0[1..].try_into().map_err(|_| Error::InvalidKey)?)
            .map_err(|_| Error::InvalidKey)
    }
    fn secp(&self) -> Result<secp256k1::PublicKey, Error> {
        secp256k1::PublicKey::from_slice(&self.0).map_err(|_| Error::InvalidKey)
    }
    pub(super) fn is_secp(self) -> bool {
        matches!(self.0[0], 2 | 3)
    }

    pub(super) fn verify(
        self,
        preimage: &[u8],
        signature: &[u8],
        low_s: bool,
    ) -> Result<(), Error> {
        if self.is_secp() {
            let mut sig = Signature::from_der(signature).map_err(|_| Error::Signature)?;
            if sig.serialize_der().as_ref() != signature {
                return Err(Error::Signature);
            }
            if !low_s {
                sig.normalize_s();
            }
            use sha2::{Digest, Sha512};
            let mut digest = [0; 32];
            digest.copy_from_slice(&Sha512::digest(preimage)[..32]);
            Secp256k1::verification_only()
                .verify_ecdsa(Message::from_digest(digest), &sig, &self.secp()?)
                .map_err(|_| Error::Signature)
        } else {
            let sig =
                ed25519_dalek::Signature::from_slice(signature).map_err(|_| Error::Signature)?;
            self.ed()?
                .verify_strict(preimage, &sig)
                .map_err(|_| Error::Signature)
        }
    }
}
