//! XRPL header and closed transaction set comparisons. The offline quorum module requires independent trust inputs.
//! A match alone establishes neither ledger authenticity nor field validity.

mod digest;
mod header;
pub mod ingest;
pub mod protocol;
mod transaction;

pub use header::{
    HashMismatch, HeaderLengthError, LedgerHash, ParseLedgerHashError, RawLedgerHeader,
};

pub use transaction::{TransactionError, TransactionId, TransactionLeaf, TransactionRoot};

pub mod evidence;
mod object;

pub mod quorum;

pub mod body;
