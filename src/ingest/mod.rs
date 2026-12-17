//! Bound and verify untrusted ledger replies before use.
mod decode;
use crate::{HashMismatch, LedgerHash, RawLedgerHeader, TransactionError};
use std::{error::Error, fmt};

/// Limit on the entire uncompressed JSON body, including any ancillary fields.
pub const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
const MAX_LEDGERS: u32 = 256;
const MAX_ATTEMPTS: u8 = 3;

/// A completely compared range with no authenticated anchor.
#[derive(Debug)]
pub struct UnanchoredRange {
    first: u32,
    last: u32,
    last_hash: LedgerHash,
    transactions: usize,
    retries: u32,
}

impl UnanchoredRange {
    pub fn first(&self) -> u32 {
        self.first
    }
    pub fn last(&self) -> u32 {
        self.last
    }
    pub fn last_hash(&self) -> LedgerHash {
        self.last_hash
    }
    pub fn transactions(&self) -> usize {
        self.transactions
    }
    pub fn retries(&self) -> u32 {
        self.retries
    }
}

impl fmt::Display for UnanchoredRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "unanchored first={} last={} ledgers={} transactions={} last_hash={} retries={}",
            self.first,
            self.last,
            self.last - self.first + 1,
            self.transactions,
            self.last_hash,
            self.retries
        )
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum FetchError {
    Timeout,
    Disconnected,
    Http(u16),
    TooLarge,
    Transport,
    Framing,
}

#[derive(Debug, Eq, PartialEq)]
pub enum Problem {
    Fetch(FetchError),
    Truncated,
    Unavailable,
    Malformed,
    Sequence {
        expected: u32,
        actual: u32,
    },
    Header(HashMismatch),
    ParentHash {
        expected: LedgerHash,
        actual: LedgerHash,
    },
    ParentTime {
        expected: u32,
        actual: u32,
    },
    TransactionId {
        index: usize,
    },
    Transactions(TransactionError),
}

impl Problem {
    fn transient(&self) -> bool {
        matches!(
            self,
            Self::Truncated
                | Self::Unavailable
                | Self::Fetch(
                    FetchError::Timeout
                        | FetchError::Disconnected
                        | FetchError::Http(408 | 429 | 500 | 502 | 503 | 504)
                )
        )
    }
}

#[derive(Debug, Eq, PartialEq)]
pub enum IngestError {
    Range,
    Gap {
        sequence: u32,
        last: u32,
        attempts: u8,
        reason: Problem,
    },
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Range => write!(
                f,
                "expected 1 to {MAX_LEDGERS} consecutive nonzero ledger sequences"
            ),
            Self::Gap {
                sequence,
                last,
                attempts,
                reason,
            } => {
                write!(f, "unanchored gap={sequence}..={last} attempts={attempts} ")?;
                match reason {
                    Problem::Header(e) => e.fmt(f),
                    Problem::Transactions(e) => e.fmt(f),
                    Problem::ParentHash { expected, actual } => {
                        write!(f, "parent hash mismatch, expected {expected}, got {actual}")
                    }
                    Problem::ParentTime { expected, actual } => write!(
                        f,
                        "parent close time mismatch, expected {expected}, got {actual}"
                    ),
                    Problem::TransactionId { index } => {
                        write!(f, "transaction ID mismatch at position {index}")
                    }
                    Problem::Sequence { expected, actual } => {
                        write!(f, "expected sequence {expected}, got {actual}")
                    }
                    Problem::Fetch(e) => write!(f, "fetch failed ({e:?})"),
                    Problem::Truncated => f.write_str("truncated JSON"),
                    Problem::Unavailable => f.write_str("ledger unavailable"),
                    Problem::Malformed => f.write_str("malformed API v2 ledger response"),
                }
            }
        }
    }
}

impl Error for IngestError {}

/// Compare a single unanchored API v2 response, including its complete set.
/// Supply the preceding header to require consecutive sequence, hash and time.
pub fn compare_ledger(
    bytes: &[u8],
    sequence: u32,
    previous: Option<&RawLedgerHeader>,
) -> Result<(RawLedgerHeader, usize), Problem> {
    if sequence == 0 {
        return Err(Problem::Malformed);
    }
    if let Some(parent) = previous {
        let expected = parent.sequence().checked_add(1).ok_or(Problem::Malformed)?;
        if sequence != expected {
            return Err(Problem::Sequence {
                expected,
                actual: sequence,
            });
        }
    }
    decode::check(bytes, sequence, previous)
}

/// Check the local range bound before opening any input.
pub fn check_bounds(first: u32, last: u32) -> Result<(), IngestError> {
    if first == 0
        || last
            .checked_sub(first)
            .is_none_or(|span| span >= MAX_LEDGERS)
    {
        return Err(IngestError::Range);
    }
    Ok(())
}

/// Fetch and compare an inclusive range. The callback takes a sequence and
/// one-based attempt. It must bound reads before returning the raw JSON body.
/// A transient failure retries only that sequence. No partial result escapes.
pub fn check_range(
    first: u32,
    last: u32,
    mut fetch: impl FnMut(u32, u8) -> Result<Vec<u8>, FetchError>,
) -> Result<UnanchoredRange, IngestError> {
    check_bounds(first, last)?;
    let mut previous: Option<RawLedgerHeader> = None;
    let mut transactions = 0;
    let mut retries = 0;
    for sequence in first..=last {
        let ((header, count), extra) = retry(sequence, last, |attempt| {
            fetch(sequence, attempt)
                .map_err(Problem::Fetch)
                .and_then(|bytes| decode::check(&bytes, sequence, previous.as_ref()))
        })?;
        retries += extra;
        // At most 256 sets of 65,536 pairs. Only advance after the full root check.
        transactions += count;
        previous = Some(header);
    }
    let last_hash = previous.ok_or(IngestError::Range)?.hash();
    Ok(UnanchoredRange {
        first,
        last,
        last_hash,
        transactions,
        retries,
    })
}

fn retry<T>(
    sequence: u32,
    last: u32,
    mut request: impl FnMut(u8) -> Result<T, Problem>,
) -> Result<(T, u32), IngestError> {
    let mut attempts = 1;
    loop {
        match request(attempts) {
            Ok(value) => return Ok((value, u32::from(attempts - 1))),
            Err(reason) if reason.transient() && attempts < MAX_ATTEMPTS => attempts += 1,
            Err(reason) => {
                return Err(IngestError::Gap {
                    sequence,
                    last,
                    attempts,
                    reason,
                });
            }
        }
    }
}

/// Complete opaque rows, released only after every commitment matches.
pub struct ComparedBody {
    pub header: RawLedgerHeader,
    pub rows: Vec<(Vec<u8>, Vec<u8>)>,
}
pub fn compare_body(bytes: &[u8], sequence: u32) -> Result<ComparedBody, Problem> {
    compare_body_network(bytes, sequence, None)
}
/// Bind optional concise transaction identifiers to the selected network.
pub fn compare_body_network(
    bytes: &[u8],
    sequence: u32,
    network: Option<u32>,
) -> Result<ComparedBody, Problem> {
    if sequence == 0 {
        return Err(Problem::Malformed);
    }
    let mut rows = Vec::new();
    let (header, _) = decode::visit(bytes, sequence, None, network, |tx, meta| {
        rows.push((tx, meta))
    })?;
    Ok(ComparedBody { header, rows })
}
