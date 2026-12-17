use super::{FetchError, MAX_RESPONSE_BYTES, Problem};
use crate::object::{Object, present};
use crate::{
    RawLedgerHeader, TransactionError, TransactionLeaf, TransactionRoot, transaction::MAX_VL,
};
use serde::{
    Deserialize, Deserializer,
    de::{self, IgnoredAny, SeqAccess, Visitor},
};
use std::fmt;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Envelope<'a> {
    #[serde(borrow)]
    result: Object<Reply<'a>>,
    #[serde(rename = "warnings")]
    _warnings: Option<IgnoredAny>,
    #[serde(rename = "warning")]
    _warning: Option<IgnoredAny>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply<'a> {
    status: &'a str,
    #[serde(rename = "type", default, deserialize_with = "present")]
    response_type: Option<&'a str>,
    #[serde(default, deserialize_with = "present")]
    error: Option<&'a str>,
    #[serde(default, deserialize_with = "present")]
    error_code: Option<IgnoredAny>,
    #[serde(default, deserialize_with = "present")]
    error_message: Option<IgnoredAny>,
    #[serde(default, deserialize_with = "present")]
    request: Option<IgnoredAny>,
    #[serde(default, deserialize_with = "present")]
    ledger_index: Option<u32>,
    #[serde(default, deserialize_with = "present")]
    ledger_hash: Option<&'a str>,
    #[serde(borrow, default, deserialize_with = "present")]
    ledger: Option<Object<Ledger<'a>>>,
    #[serde(rename = "validated", default, deserialize_with = "present")]
    _validated: Option<bool>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Ledger<'a> {
    closed: bool,
    ledger_data: &'a str,
    #[serde(borrow, deserialize_with = "rows")]
    transactions: Vec<Row<'a>>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Row<'a> {
    #[serde(default, deserialize_with = "present")]
    ctid: Option<&'a str>,
    tx_blob: &'a str,
    meta_blob: &'a str,
    hash: &'a str,
}

fn rows<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<Row<'de>>, D::Error> {
    struct Rows;
    impl<'de> Visitor<'de> for Rows {
        type Value = Vec<Row<'de>>;
        fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
            f.write_str("a bounded transaction array")
        }
        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut rows = Vec::new();
            while let Some(Object(row)) = seq.next_element()? {
                if rows.len() == TransactionRoot::MAX_PAIRS {
                    return Err(de::Error::custom("too many transactions"));
                }
                rows.push(row);
            }
            Ok(rows)
        }
    }
    d.deserialize_seq(Rows)
}

fn hex(text: &str, max: usize) -> Result<Vec<u8>, Problem> {
    if text.is_empty()
        || text.len() > max * 2
        || !text.len().is_multiple_of(2)
        || !text.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(Problem::Malformed);
    }
    (0..text.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| Problem::Malformed))
        .collect()
}

// Serde skips diagnostics such as "warnings" iteratively. Cap nesting there
// too, before its scratch buffer can grow. Serde checks the full JSON syntax.
fn bound_depth(bytes: &[u8]) -> Result<(), Problem> {
    let mut depth = 0_u8;
    let mut quoted = false;
    let mut escaped = false;
    for &byte in bytes {
        if escaped {
            escaped = false;
        } else if byte == b'"' {
            quoted = !quoted;
        } else if quoted {
            escaped = byte == b'\\';
        } else if matches!(byte, b'{' | b'[') {
            if depth == 16 {
                return Err(Problem::Malformed);
            }
            depth += 1;
        } else if matches!(byte, b'}' | b']') {
            depth = depth.checked_sub(1).ok_or(Problem::Malformed)?;
        }
    }
    Ok(())
}

pub(super) fn check(
    bytes: &[u8],
    expected: u32,
    previous: Option<&RawLedgerHeader>,
) -> Result<(RawLedgerHeader, usize), Problem> {
    visit(bytes, expected, previous, None, |_, _| {})
}

// The sink is private scratch. Discard it on any error, including a bad root.
pub(super) fn visit(
    bytes: &[u8],
    expected: u32,
    previous: Option<&RawLedgerHeader>,
    mut network: Option<u32>,
    mut pair: impl FnMut(Vec<u8>, Vec<u8>),
) -> Result<(RawLedgerHeader, usize), Problem> {
    if bytes.len() > MAX_RESPONSE_BYTES {
        return Err(Problem::Fetch(FetchError::TooLarge));
    }
    bound_depth(bytes)?;
    let text = std::str::from_utf8(bytes).map_err(|_| Problem::Malformed)?;
    let Object(envelope): Object<Envelope<'_>> = serde_json::from_str(text).map_err(|e| {
        if e.is_eof() {
            Problem::Truncated
        } else {
            Problem::Malformed
        }
    })?;
    let Object(reply) = envelope.result;
    if reply.response_type.is_some_and(|kind| kind != "response") {
        return Err(Problem::Malformed);
    }
    if let Some(actual) = reply.ledger_index
        && actual != expected
    {
        return Err(Problem::Sequence { expected, actual });
    }
    if reply.status == "error"
        && matches!(
            reply.error,
            Some("lgrNotFound" | "tooBusy" | "notReady" | "noNetwork")
        )
        && reply.ledger.is_none()
        && reply.ledger_hash.is_none()
    {
        return Err(Problem::Unavailable);
    }
    if reply.status != "success"
        || reply.error.is_some()
        || reply.error_code.is_some()
        || reply.error_message.is_some()
        || reply.request.is_some()
        || reply.ledger_index.is_none()
    {
        return Err(Problem::Malformed);
    }
    let Object(ledger) = reply.ledger.ok_or(Problem::Malformed)?;
    if !ledger.closed {
        return Err(Problem::Malformed);
    }
    let body = hex(ledger.ledger_data, RawLedgerHeader::LEN)?;
    let header = RawLedgerHeader::try_from(body.as_slice()).map_err(|_| Problem::Malformed)?;
    let actual = header.sequence();
    if actual != expected {
        return Err(Problem::Sequence { expected, actual });
    }
    let hash = reply
        .ledger_hash
        .ok_or(Problem::Malformed)?
        .parse()
        .map_err(|_| Problem::Malformed)?;
    header.check_hash(hash).map_err(Problem::Header)?;
    if let Some(parent) = previous {
        let expected = parent.hash();
        let actual = header.parent_hash();
        if actual != expected {
            return Err(Problem::ParentHash { expected, actual });
        }
        let expected = parent.close_time();
        let actual = header.parent_close_time();
        if actual != expected {
            return Err(Problem::ParentTime { expected, actual });
        }
    }
    let count = ledger.transactions.len();
    // Even if all response bytes were hex, the payload would fit the transaction set limit.
    const { assert!(MAX_RESPONSE_BYTES / 2 <= TransactionRoot::MAX_PAYLOAD_BYTES) };
    let mut leaves = Vec::new();
    leaves
        .try_reserve_exact(count)
        .map_err(|_| Problem::Transactions(TransactionError::AllocationFailed))?;
    let mut positions = std::collections::BTreeSet::new();
    for (index, row) in ledger.transactions.into_iter().enumerate() {
        let tx = hex(row.tx_blob, MAX_VL)?;
        let meta = hex(row.meta_blob, MAX_VL)?;
        if let Some(text) = row.ctid {
            // XLS-15 is an auxiliary locator. Its position comes from the
            // committed metadata, never from the provider's array order.
            let id = crate::protocol::Ctid::parse(text).map_err(|_| Problem::Malformed)?;
            let net = *network.get_or_insert(id.network);
            if id.sequence != expected
                || id.network != net
                || id.index as usize >= count
                || !positions.insert(id.index)
                || crate::protocol::Ctid::for_pair(expected, net, &tx, &meta).ok() != Some(id)
            {
                return Err(Problem::Malformed);
            }
        }
        let leaf = TransactionLeaf::new(&tx, &meta).map_err(Problem::Transactions)?;
        if leaf.id().as_bytes().as_slice() != hex(row.hash, 32)? {
            return Err(Problem::TransactionId { index });
        }
        leaves.push(leaf);
        pair(tx, meta);
    }
    let root = TransactionRoot::from_leaves(&mut leaves).map_err(Problem::Transactions)?;
    header.check_root(root).map_err(Problem::Transactions)?;
    Ok((header, count))
}
