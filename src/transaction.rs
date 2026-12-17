//! Commitments over opaque transaction and metadata bytes. No field decoding.
use crate::digest::{display_hex, sha512_half};
use std::{error::Error, fmt};

pub(crate) const MAX_VL: usize = 918_744;

/// The TXN digest of a serialized transaction, including any signatures.
#[derive(Debug, Copy, Clone, Eq, PartialEq, Ord, PartialOrd)]
pub struct TransactionId([u8; 32]);

impl TransactionId {
    /// Hash a nonempty blob that fits the closed transaction VL framing.
    pub fn compute(tx: &[u8]) -> Result<Self, TransactionError> {
        if !(1..=MAX_VL).contains(&tx.len()) {
            return Err(TransactionError::InvalidTransactionLength(tx.len()));
        }
        Ok(Self(sha512_half(b"TXN\0", &[tx])))
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for TransactionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        display_hex(&self.0, f)
    }
}

// Only the first 'width' bytes of the buffer belong to the preimage.
pub(crate) fn vl_prefix(len: usize) -> Option<([u8; 3], usize)> {
    match len {
        0..=192 => Some(([len as u8, 0, 0], 1)),
        193..=12_480 => {
            let [hi, lo] = ((len - 193) as u16).to_be_bytes();
            Some(([193 + hi, lo, 0], 2))
        }
        12_481..=MAX_VL => {
            let [_, hi, mid, lo] = ((len - 12_481) as u32).to_be_bytes();
            Some(([241 + hi, mid, lo], 3))
        }
        _ => None,
    }
}

/// One recomputed key and its SND digest. The payload is never retained.
#[derive(Debug)]
pub struct TransactionLeaf {
    id: TransactionId,
    hash: [u8; 32],
}

impl TransactionLeaf {
    /// Frame both nonempty blobs in their original order, including failed transactions.
    pub fn new(tx: &[u8], metadata: &[u8]) -> Result<Self, TransactionError> {
        let (tx_prefix, tx_width) =
            vl_prefix(tx.len()).ok_or(TransactionError::InvalidTransactionLength(tx.len()))?;
        let (meta_prefix, meta_width) = vl_prefix(metadata.len())
            .filter(|_| !metadata.is_empty())
            .ok_or(TransactionError::InvalidMetadataLength(metadata.len()))?;
        let id = TransactionId::compute(tx)?;
        let hash = sha512_half(
            b"SND\0",
            &[
                &tx_prefix[..tx_width],
                tx,
                &meta_prefix[..meta_width],
                metadata,
                id.as_bytes(),
            ],
        );
        Ok(Self { id, hash })
    }

    pub fn id(&self) -> TransactionId {
        self.id
    }

    pub fn hash(&self) -> &[u8; 32] {
        &self.hash
    }
}

/// A computed or supplied transaction commitment with no authentication status.
#[derive(Debug, Copy, Clone, Eq, PartialEq)]
pub struct TransactionRoot(pub(crate) [u8; 32]);

impl TransactionRoot {
    /// Local resource limits, independent of protocol validity.
    pub const MAX_PAIRS: usize = 65_536;
    pub const MAX_PAYLOAD_BYTES: usize = 64 * 1024 * 1024;

    /// Reconstruct the closed SHAMap from explicit (transaction, metadata) pairs.
    /// Order is arbitrary. Duplicate transaction IDs are errors.
    pub fn compute(pairs: &[(&[u8], &[u8])]) -> Result<Self, TransactionError> {
        if pairs.len() > Self::MAX_PAIRS {
            return Err(TransactionError::TooManyTransactions(pairs.len()));
        }
        let mut remaining = Self::MAX_PAYLOAD_BYTES;
        for &(tx, meta) in pairs {
            if !(1..=MAX_VL).contains(&tx.len()) {
                return Err(TransactionError::InvalidTransactionLength(tx.len()));
            }
            if !(1..=MAX_VL).contains(&meta.len()) {
                return Err(TransactionError::InvalidMetadataLength(meta.len()));
            }
            remaining = remaining
                .checked_sub(tx.len())
                .and_then(|n| n.checked_sub(meta.len()))
                .ok_or(TransactionError::PayloadTooLarge)?;
        }

        let mut leaves = Vec::new();
        leaves
            .try_reserve_exact(pairs.len())
            .map_err(|_| TransactionError::AllocationFailed)?;
        for &(tx, meta) in pairs {
            leaves.push(TransactionLeaf::new(tx, meta)?);
        }
        Self::from_leaves(&mut leaves)
    }

    // Callers preflight the payload and compute each leaf from the original bytes.
    pub(crate) fn from_leaves(leaves: &mut [TransactionLeaf]) -> Result<Self, TransactionError> {
        leaves.sort_unstable_by_key(|leaf| leaf.id);
        inner(leaves, 0).map(Self)
    }

    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl fmt::Display for TransactionRoot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        display_hex(&self.0, f)
    }
}

// Each call owns one 16-slot inner node. Sorted keys make each branch contiguous.
// Even a singleton root is an inner node. Below it, singleton groups are leaves.
fn inner(leaves: &[TransactionLeaf], depth: usize) -> Result<[u8; 32], TransactionError> {
    let Some(first) = leaves.first() else {
        return Ok([0; 32]);
    };
    if depth == 64 {
        // Multiple leaves shared all 64 nibbles of the key.
        return Err(TransactionError::DuplicateId(first.id));
    }
    let branch = |leaf: &TransactionLeaf| {
        let byte = leaf.id.0[depth / 2];
        if depth.is_multiple_of(2) {
            byte >> 4
        } else {
            byte & 15
        }
    };
    let mut children = [[0; 32]; 16];
    for group in leaves.chunk_by(|a, b| branch(a) == branch(b)) {
        children[usize::from(branch(&group[0]))] = if let [leaf] = group {
            leaf.hash
        } else {
            inner(group, depth + 1)?
        };
    }
    Ok(sha512_half(b"MIN\0", &[children.as_flattened()]))
}

#[derive(Debug, Eq, PartialEq)]
pub enum TransactionError {
    InvalidTransactionLength(usize),
    InvalidMetadataLength(usize),
    TooManyTransactions(usize),
    PayloadTooLarge,
    AllocationFailed,
    DuplicateId(TransactionId),
    RootMismatch {
        expected: TransactionRoot,
        actual: TransactionRoot,
    },
}

impl fmt::Display for TransactionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTransactionLength(n) => {
                write!(f, "transaction length {n} outside 1..={MAX_VL}")
            }
            Self::InvalidMetadataLength(n) => write!(f, "metadata length {n} outside 1..={MAX_VL}"),
            Self::TooManyTransactions(n) => write!(
                f,
                "{n} transactions exceed limit {}",
                TransactionRoot::MAX_PAIRS
            ),
            Self::PayloadTooLarge => write!(
                f,
                "transaction payload exceeds {} bytes",
                TransactionRoot::MAX_PAYLOAD_BYTES
            ),
            Self::AllocationFailed => f.write_str("could not reserve transaction leaves"),
            Self::DuplicateId(id) => write!(f, "duplicate transaction ID {id}"),
            Self::RootMismatch { expected, actual } => write!(
                f,
                "transaction root mismatch, expected {expected}, got {actual}"
            ),
        }
    }
}

impl Error for TransactionError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_vl_widths_and_rejections() {
        for (len, expected) in [
            (0, &[0][..]),
            (1, &[1]),
            (192, &[0xc0]),
            (193, &[0xc1, 0]),
            (12_480, &[0xf0, 0xff]),
            (12_481, &[0xf1, 0, 0]),
            (918_744, &[0xfe, 0xd4, 0x17]),
        ] {
            let (prefix, width) = vl_prefix(len).unwrap();
            assert_eq!(&prefix[..width], expected);
        }
        assert_eq!(vl_prefix(918_745), None);
        assert_eq!(vl_prefix(usize::MAX), None);
    }

    #[test]
    fn divergence_at_the_last_nibble() {
        // Fabricated internal keys and hashes, unreachable through the public API.
        let mut second = [0; 32];
        second[31] = 1;
        let leaves = [
            TransactionLeaf {
                id: TransactionId([0; 32]),
                hash: [1; 32],
            },
            TransactionLeaf {
                id: TransactionId(second),
                hash: [2; 32],
            },
        ];
        let root = TransactionRoot(inner(&leaves, 0).unwrap());
        assert_eq!(
            root.to_string(),
            "0C9F2F6FCD445DE89E8DB618F8341BD403D453483E2492D38C0E281A9DFC3831"
        );
    }
}
