use crate::digest::{display_hex, sha512_half};
use crate::{TransactionError, TransactionRoot};
use std::{error::Error, fmt, str::FromStr};

/// One unprefixed header body. Only the length has been checked.
#[derive(Debug)]
pub struct RawLedgerHeader([u8; Self::LEN]);

impl TryFrom<&[u8]> for RawLedgerHeader {
    type Error = HeaderLengthError;

    fn try_from(bytes: &[u8]) -> Result<Self, Self::Error> {
        bytes.try_into().map(Self).map_err(|_| HeaderLengthError {
            actual: bytes.len(),
        })
    }
}

impl RawLedgerHeader {
    /// Size of the body without a domain prefix or appended hash.
    pub const LEN: usize = 118;

    /// Exact unprefixed wire bytes, without any authority claim.
    pub fn wire_bytes(&self) -> &[u8; Self::LEN] {
        &self.0
    }

    /// Compute SHA-512Half over the XRPL ledger domain and the unchanged body.
    pub fn hash(&self) -> LedgerHash {
        LedgerHash(sha512_half(b"LWR\0", &[&self.0]))
    }

    /// Sequence as encoded in the body, independent of RPC fields.
    pub fn sequence(&self) -> u32 {
        u32::from_be_bytes([self.0[0], self.0[1], self.0[2], self.0[3]])
    }

    pub fn parent_hash(&self) -> LedgerHash {
        let mut bytes = [0; 32];
        bytes.copy_from_slice(&self.0[12..44]);
        LedgerHash(bytes)
    }

    pub fn parent_close_time(&self) -> u32 {
        u32::from_be_bytes([self.0[108], self.0[109], self.0[110], self.0[111]])
    }

    pub fn close_time(&self) -> u32 {
        u32::from_be_bytes([self.0[112], self.0[113], self.0[114], self.0[115]])
    }

    /// Account state commitment supplied in the header.
    pub fn state_root(&self) -> [u8; 32] {
        let mut root = [0; 32];
        root.copy_from_slice(&self.0[76..108]);
        root
    }

    /// The closed transaction root supplied in this untrusted header.
    pub fn transaction_root(&self) -> TransactionRoot {
        let mut bytes = [0; 32];
        bytes.copy_from_slice(&self.0[44..76]);
        TransactionRoot(bytes)
    }

    /// Compare an explicit set of (transaction, metadata) pairs with the header.
    /// Never substitute an empty slice for missing evidence.
    pub fn check_transactions(&self, pairs: &[(&[u8], &[u8])]) -> Result<(), TransactionError> {
        self.check_root(TransactionRoot::compute(pairs)?)
    }

    pub(crate) fn check_root(&self, actual: TransactionRoot) -> Result<(), TransactionError> {
        let expected = self.transaction_root();
        if actual == expected {
            Ok(())
        } else {
            Err(TransactionError::RootMismatch { expected, actual })
        }
    }

    /// Compare against a supplied digest. A match grants no authority.
    pub fn check_hash(&self, expected: LedgerHash) -> Result<(), HashMismatch> {
        let actual = self.hash();
        if actual == expected {
            Ok(())
        } else {
            Err(HashMismatch { expected, actual })
        }
    }
}

/// A computed or supplied digest, displayed as 64 uppercase hex digits.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct LedgerHash(pub(crate) [u8; 32]);

impl LedgerHash {
    /// Raw digest for comparison with binary observations.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for LedgerHash {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        display_hex(&self.0, f)
    }
}

impl FromStr for LedgerHash {
    type Err = ParseLedgerHashError;

    fn from_str(hex: &str) -> Result<Self, Self::Err> {
        crate::digest::parse_hex(hex)
            .map(Self)
            .ok_or(ParseLedgerHashError)
    }
}

#[derive(Debug, Eq, PartialEq)]
pub struct HeaderLengthError {
    pub actual: usize,
}

impl fmt::Display for HeaderLengthError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "expected {} header bytes, got {}",
            RawLedgerHeader::LEN,
            self.actual
        )
    }
}

impl Error for HeaderLengthError {}

#[derive(Debug, Eq, PartialEq)]
pub struct ParseLedgerHashError;

impl fmt::Display for ParseLedgerHashError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("expected exactly 64 ASCII hex digits")
    }
}

impl Error for ParseLedgerHashError {}

#[derive(Debug, Eq, PartialEq)]
pub struct HashMismatch {
    pub expected: LedgerHash,
    pub actual: LedgerHash,
}

impl fmt::Display for HashMismatch {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "header hash mismatch, expected {}, got {}",
            self.expected, self.actual
        )
    }
}

impl Error for HashMismatch {}

impl RawLedgerHeader {
    /// Compare a complete predecessor with this descendant. The starting
    /// descendant's authority must be established separately by the caller.
    pub fn check_parent_body(
        &self,
        parent: &Self,
        pairs: &[(&[u8], &[u8])],
    ) -> Result<(), &'static str> {
        if parent.sequence() == 0
            || parent.sequence().checked_add(1) != Some(self.sequence())
            || self.parent_close_time() != parent.close_time()
            || self.close_time() <= parent.close_time()
            || self.parent_hash() != parent.hash()
        {
            return Err("invalid parent link");
        }
        parent
            .check_transactions(pairs)
            .map_err(|_| "invalid predecessor body")
    }
}
