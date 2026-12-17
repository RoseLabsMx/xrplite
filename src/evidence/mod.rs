//! Offline signature and time-scoped listing checks. No network identity or quorum.
mod history;
mod keys;
mod list;
mod wire;

pub(crate) use history::MAX_MASTERS;
pub use history::{History, Votes};
pub use keys::PublicKey;
pub use list::SignedList;
pub use wire::{Manifest, Validation};

/// Evidence failures. No failing operation supplies an authorized vote.
#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub enum Error {
    Limit,
    Malformed,
    Unsupported,
    InvalidKey,
    Signature,
    Untrusted,
    Conflict,
    Duplicate,
    Revoked,
    Stale,
    Future,
    Expired,
    Clock,
    Partial,
    Sequence,
    Unavailable,
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "evidence check failed ({self:?})")
    }
}

impl std::error::Error for Error {}
