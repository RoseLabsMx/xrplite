//! A bounded, root-checked transaction set. Authority belongs to the chain.
use crate::{RawLedgerHeader, TransactionError, TransactionRoot};

#[derive(Debug)]
pub enum Error {
    Limit,
    Format,
    Transactions(TransactionError),
}
impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "storage failure ({self:?})")
    }
}
impl std::error::Error for Error {}
type Result<T> = std::result::Result<T, Error>;
pub type Pair<'a> = (&'a [u8], &'a [u8]);
/// Immutable verified body snapshot. A retained snapshot does not establish
/// ongoing coverage after a halt or prune.
pub struct Body(Vec<u8>);
const MAX_BODY: usize = 4 + 8 * TransactionRoot::MAX_PAIRS + TransactionRoot::MAX_PAYLOAD_BYTES;
struct Cursor<'a>(&'a [u8]);
impl<'a> Cursor<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        self.0.split_off(..n).ok_or(Error::Format)
    }
    fn number(&mut self) -> Result<u32> {
        Ok(u32::from_be_bytes(
            self.take(4)?.try_into().map_err(|_| Error::Format)?,
        ))
    }
    fn count(&mut self, max: usize) -> Result<usize> {
        let n = self.number()? as usize;
        if n > max { Err(Error::Limit) } else { Ok(n) }
    }
    fn blob(&mut self, max: usize) -> Result<&'a [u8]> {
        let n = self.count(max)?;
        self.take(n)
    }
    fn end(self) -> Result<()> {
        if self.0.is_empty() {
            Ok(())
        } else {
            Err(Error::Format)
        }
    }
}
impl Body {
    /// Bounded portable body frame. This does not confer ledger authority.
    pub const MAX_BYTES: usize = MAX_BODY;
    pub fn bytes(&self) -> &[u8] {
        &self.0
    }
    pub fn decode(raw: &[u8]) -> Result<Vec<Pair<'_>>> {
        if raw.len() > MAX_BODY {
            return Err(Error::Limit);
        }
        decode_pairs(raw)
    }
    pub fn encode(header: &RawLedgerHeader, pairs: &[Pair<'_>]) -> Result<Self> {
        header
            .check_transactions(pairs)
            .map_err(Error::Transactions)?;
        let size = 4 + pairs
            .iter()
            .map(|(t, m)| 8 + t.len() + m.len())
            .sum::<usize>();
        let mut out = Vec::with_capacity(size);
        out.extend((pairs.len() as u32).to_be_bytes());
        for &(tx, meta) in pairs {
            for data in [tx, meta] {
                out.extend((data.len() as u32).to_be_bytes());
                out.extend(data);
            }
        }
        Ok(Self(out))
    }
    pub fn pairs(&self) -> Result<Vec<Pair<'_>>> {
        decode_pairs(&self.0)
    }
}

fn decode_pairs(bytes: &[u8]) -> Result<Vec<Pair<'_>>> {
    let mut c = Cursor(bytes);
    let mut pairs = Vec::new();
    for _ in 0..c.count(TransactionRoot::MAX_PAIRS)? {
        pairs.push((
            c.blob(crate::transaction::MAX_VL)?,
            c.blob(crate::transaction::MAX_VL)?,
        ));
    }
    c.end()?;
    Ok(pairs)
}
