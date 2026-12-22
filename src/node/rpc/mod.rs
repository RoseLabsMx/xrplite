//! Read-only, bounded XRPL subset. State is locked only during a single snapshot.
use super::*;
use log::{Level, Log};
use serde::Deserialize;
use serde_json::{Value, json};
use std::ops::RangeInclusive;
use worker::{Shared, State, lock};
use xrplite::{RawLedgerHeader, TransactionId};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Http {
    method: String,
    params: Option<Vec<Params>>,
    id: Option<Value>,
}
#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Params {
    command: Option<String>,
    id: Option<Value>,
    api_version: Option<u8>,
    ledger_index: Option<Value>,
    ledger_hash: Option<String>,
    transactions: bool,
    expand: bool,
    binary: bool,
    owner_funds: bool,
    account: Option<String>,
    account_root: Option<String>,
    transaction: Option<String>,
    ctid: Option<String>,
    tx_hash: Option<String>,
    min_ledger: Option<u32>,
    max_ledger: Option<u32>,
    streams: Option<Vec<String>>,
}
#[derive(Default)]
pub struct Subscription {
    ledger: bool,
    tx: bool,
    binary: bool,
    cursor: u32,
    v2: bool,
    waiting_at: Option<u32>,
}

// RPC tests load a signed, time-limited fixture from a fixed epoch.
#[cfg(test)]
fn now() -> Result<u32> {
    Ok(850777400)
}
struct View {
    range: RangeInclusive<u32>,
    at: u32,
    latest: bool,
    waiting: bool,
}
impl View {
    fn fresh(&self) -> Result<()> {
        require(self.latest, "notReady")
    }
}
pub(super) fn ready(state: &mut State) -> bool {
    available(state, now).is_ok_and(|(_, view)| view.latest)
}
fn available(
    s: &mut State,
    clock: impl FnOnce() -> Result<u32>,
) -> Result<(&mut chain::Chain, View)> {
    let st = s.native.as_mut().ok_or("noNetwork")?;
    let c = s
        .authority
        .as_ref()
        .ok_or("notReady")?
        .lock()
        .map_err(|_| "notReady")?;
    require(!c.blocked, "notReady")?;
    if let Some(j) = &c.journal {
        j.stable()?;
    }
    let range = st.coverage()?.ok_or("notReady")?;
    let at = clock()?;
    let healthy = c.healthy(at) && c.peers.diversity() >= 2 && st.pending.is_none();
    let low_latency = c.tuning == live::Tuning::LOW_LATENCY && c.last_event <= at;
    drop(c);
    let first = *range.start();
    let tip = *range.end();
    let child = st.header(tip)?;
    let ahead = child.close_time().saturating_sub(at);
    let mut end = tip;
    if ahead > 0 {
        // Strictly increasing verified closes make the visible prefix unique.
        // First find the due prefix for all selectors, including tx scans.
        require(st.header(first)?.close_time() <= at, "notReady")?;
        let mut low = first;
        while low < end {
            let mid = low + (end - low).div_ceil(2);
            if st.header(mid)?.close_time() <= at {
                low = mid;
            } else {
                end = mid - 1;
            }
        }
    }
    let waiting = healthy && (1..=5).contains(&ahead);
    let last = st.header(end)?;
    let recent = at
        .checked_sub(last.close_time())
        .is_some_and(|age| age <= s.max_age);
    let latest = healthy
        && recent
        && (ahead == 0
            || (waiting
                && end.checked_add(1) == Some(tip)
                && st.support(end)? == end
                && st.support(tip)? == tip
                && anchor::linked(last, child).is_ok()));
    // The same direct pair that permits a fresh parent can expose its
    // guarded successor within two seconds of the recorded close. Require
    // the decision's signing median to be due and fresh through that close.
    // Never use a peer timestamp, or a median belonging to another ledger.
    let signed_tip = low_latency
        && latest
        && (1..=2).contains(&ahead)
        && child
            .close_time()
            .checked_sub(last.close_time())
            .is_some_and(|span| span <= s.max_age)
        && st.signing_time.is_some_and(|(n, median)| {
            n == tip
                && median <= at
                && child
                    .close_time()
                    .checked_sub(median)
                    .is_some_and(|age| age <= s.max_age.min(5))
        });
    if signed_tip {
        end = tip;
    }
    Ok((
        st,
        View {
            range: first..=end,
            at,
            latest,
            waiting: waiting && !signed_tip,
        },
    ))
}
fn lookup(st: &chain::Chain, view: &View, p: &Params) -> Result<u32> {
    let r = &view.range;
    let last = *r.end();
    if let Some(ref hash) = p.ledger_hash {
        require(p.ledger_index.is_none(), "invalidParams")?;
        let h = hash.parse().map_err(|_| "invalidParams")?;
        return st
            .ledger_sequence(h)?
            .filter(|n| r.contains(n))
            .ok_or_else(|| "lgrNotFound".into());
    }
    let n = match &p.ledger_index {
        None => {
            view.fresh()?;
            last
        }
        Some(Value::String(v)) if matches!(v.as_str(), "validated" | "closed") => {
            view.fresh()?;
            last
        }
        Some(Value::String(v)) if v.bytes().all(|b| b.is_ascii_digit()) => {
            v.parse().map_err(|_| "invalidParams")?
        }
        Some(v) => {
            u32::try_from(v.as_u64().ok_or("invalidParams")?).map_err(|_| "invalidParams")?
        }
    };
    require(r.contains(&n), "lgrNotFound")?;
    Ok(n)
}
fn close_time(h: &RawLedgerHeader) -> Result<jiff::Timestamp> {
    Ok(jiff::Timestamp::from_second(
        i64::from(h.close_time()) + 946684800,
    )?)
}
fn iso(h: &RawLedgerHeader) -> Result<String> {
    Ok(close_time(h)?.strftime("%Y-%m-%dT%H:%M:%SZ").to_string())
}
fn details(h: &RawLedgerHeader, v2: bool) -> Result<Value> {
    let b = h.wire_bytes();
    let mut value = json!({"closed":true,"ledger_index":h.sequence(),"ledger_hash":h.hash().to_string(),
 "parent_hash":h.parent_hash().to_string(),"parent_close_time":h.parent_close_time(),"close_time":h.close_time(),
 "total_coins":u64::from_be_bytes(b[4..12].try_into()?).to_string(),"close_time_resolution":b[116],"close_flags":b[117],
 "account_hash":hex(&h.state_root()),"transaction_hash":hex(h.transaction_root().as_bytes())});
    if !v2 {
        value["ledger_index"] = h.sequence().to_string().into();
    }
    if h.close_time() != 0 {
        value["close_time_iso"] = iso(h)?.into();
        value["close_time_human"] = close_time(h)?
            .strftime("%Y-%b-%d %H:%M:%S UTC")
            .to_string()
            .into();
        if b[117] & 1 != 0 {
            value["close_time_estimated"] = true.into();
        }
    }
    Ok(value)
}
fn expanded(st: &mut chain::Chain, seq: u32) -> Result<Vec<Value>> {
    expand::rows(&st.checked_body(seq)?.pairs()?)
}
fn transactions(
    st: &mut chain::Chain,
    n: u32,
    p: &Params,
    ledger_response: bool,
) -> Result<Vec<Value>> {
    if p.expand && !p.binary {
        let mut rows = expanded(st, n)?;
        rows.sort_unstable_by(|a, b| a["hash"].as_str().cmp(&b["hash"].as_str()));
        if p.api_version == Some(2) {
            let header = st.header(n)?;
            for row in &mut rows {
                let mut tx = row.take();
                let o = tx.as_object_mut().ok_or("notReady")?;
                let hash = o.remove("hash").ok_or("notReady")?;
                let meta = o.remove("metaData").ok_or("notReady")?;
                if o.contains_key("DeliverMax") {
                    o.remove("Amount");
                }
                *row = json!({"tx_json":tx,"meta":meta,"hash":hash,"ledger_index":n,"ledger_hash":header.hash().to_string(),"validated":true,"close_time_iso":iso(header)?});
            }
        }
        if ledger_response {
            // expand::rows has already checked a unique, in-range position
            // for each row. Hash sort order is unrelated to execution order.
            let meta = if p.api_version == Some(2) {
                "meta"
            } else {
                "metaData"
            };
            for row in &mut rows {
                let index = u32::try_from(
                    row[meta]["TransactionIndex"]
                        .as_u64()
                        .ok_or("unavailable")?,
                )?;
                row["ctid"] = xrplite::protocol::Ctid {
                    sequence: n,
                    index,
                    network: 0,
                }
                .encode()?
                .into();
            }
        }
        return Ok(rows);
    }
    let b = st.checked_body(n)?;
    let mut total = 0;
    let mut pairs = b
        .pairs()?
        .into_iter()
        .map(|(tx, meta)| Ok((TransactionId::compute(tx)?.to_string(), tx, meta)))
        .collect::<Result<Vec<_>>>()?;
    pairs.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let count = pairs.len();
    let mut seen = std::collections::BTreeSet::new();
    pairs
        .into_iter()
        .map(|(hash, tx, meta)| {
            if !p.expand {
                return Ok(json!(hash));
            }
            total += tx.len() + meta.len() + 100;
            require(total <= 7 << 20, "tooBusy")?;
            let mut row = if p.api_version == Some(2) {
                json!({"hash":hash,"tx_blob":hex(tx),"meta_blob":hex(meta)})
            } else {
                json!({"tx_blob":hex(tx),"meta":hex(meta)})
            };
            if ledger_response {
                let id = xrplite::protocol::Ctid::for_pair(n, 0, tx, meta)?;
                require(
                    (id.index as usize) < count && seen.insert(id.index),
                    "unavailable",
                )?;
                row["ctid"] = id.encode()?.into();
            }
            Ok(row)
        })
        .collect()
}
fn transaction(st: &mut chain::Chain, view: &View, p: &Params, entry: bool) -> Result<Value> {
    let range = &view.range;
    if let Some(text) = &p.ctid {
        require(
            !entry
                && p.transaction.is_none()
                && p.ledger_index.is_none()
                && p.ledger_hash.is_none()
                && p.min_ledger.is_none()
                && p.max_ledger.is_none(),
            "invalidParams",
        )?;
        let target = xrplite::protocol::Ctid::parse(text).map_err(|_| "invalidParams")?;
        require(target.network == 0, "invalidParams")?;
        require(range.contains(&target.sequence), "lgrNotFound")?;
        let body = st.checked_body(target.sequence)?;
        let pairs = body.pairs()?;
        let mut positions = std::collections::BTreeSet::new();
        let mut txid = None;
        for (tx, meta) in &pairs {
            let id = xrplite::protocol::Ctid::for_pair(target.sequence, target.network, tx, meta)?;
            require(
                (id.index as usize) < pairs.len() && positions.insert(id.index),
                "unavailable",
            )?;
            if id == target {
                txid = Some(TransactionId::compute(tx)?.to_string());
            }
        }
        let req = Params {
            transaction: Some(txid.ok_or("txnNotFound")?),
            ledger_index: Some(target.sequence.into()),
            binary: p.binary,
            api_version: p.api_version,
            ..Default::default()
        };
        let mut out = transaction(st, view, &req, false)?;
        out["ctid"] = text.clone().into();
        return Ok(out);
    }
    let id = if entry {
        p.tx_hash.as_ref()
    } else {
        p.transaction.as_ref()
    }
    .ok_or("invalidParams")?
    .to_ascii_uppercase();
    require(
        id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalidParams",
    )?;
    let scan = if entry || p.ledger_index.is_some() || p.ledger_hash.is_some() {
        require(
            p.min_ledger.is_none() && p.max_ledger.is_none(),
            "invalidParams",
        )?;
        let n = lookup(st, view, p)?;
        n..=n
    } else {
        let last = p.max_ledger.unwrap_or(*range.end());
        let first = p.min_ledger.unwrap_or(*range.start());
        require(
            first <= last && range.contains(&first) && range.contains(&last),
            "invalidParams",
        )?;
        first..=last
    };
    let mut budget = 64usize << 20;
    let digest: [u8; 32] = input::decode(&id)?
        .try_into()
        .map_err(|_| "invalidParams")?;
    for n in st.transaction_candidates(&digest, scan)?.into_iter().rev() {
        let b = st.checked_body(n)?;
        for (tx, meta) in b.pairs()? {
            budget = budget.checked_sub(tx.len() + meta.len()).ok_or("tooBusy")?;
            if TransactionId::compute(tx)?.to_string() != id {
                continue;
            }
            let hash = st.header(n)?.hash().to_string();
            let mut out = json!({"hash":id,"ledger_index":n,"ledger_hash":hash,"validated":true});
            if p.api_version == Some(2) {
                out["close_time_iso"] = iso(st.header(n)?)?.into();
            }
            if p.binary {
                out[if p.api_version == Some(2) {
                    "tx_blob"
                } else {
                    "tx"
                }] = hex(tx).into();
                out[if p.api_version == Some(2) {
                    "meta_blob"
                } else {
                    "meta"
                }] = hex(meta).into()
            } else {
                let mut t = expanded(st, n)?
                    .into_iter()
                    .find(|t| t["hash"] == id)
                    .ok_or("notReady")?;
                let o = t.as_object_mut().ok_or("notReady")?;
                let meta = o.remove("metaData").ok_or("notReady")?;
                if p.api_version == Some(2) || entry {
                    if p.api_version == Some(2) {
                        o.remove("hash");
                        if o.contains_key("DeliverMax") {
                            o.remove("Amount");
                        }
                    }
                    out["tx_json"] = t;
                    out[if entry && p.api_version != Some(2) {
                        "metadata"
                    } else {
                        "meta"
                    }] = meta;
                } else {
                    o.insert("meta".into(), meta);
                    o.insert("date".into(), st.header(n)?.close_time().into());
                    o.insert("ledger_index".into(), n.into());
                    o.insert("validated".into(), true.into());
                    return Ok(t);
                }
            }
            return Ok(out);
        }
    }
    if !entry && p.ledger_index.is_none() && p.ledger_hash.is_none() && p.min_ledger.is_none() {
        return Err("unavailable".into());
    }
    Err("txnNotFound".into())
}
fn closed(h: &RawLedgerHeader) -> Value {
    json!({"ledger_index":h.sequence(),"ledger_hash":h.hash().to_string(),"ledger_time":h.close_time()})
}
fn account_query(s: &Shared, p: &Params, info: bool) -> Result<Value> {
    require(
        matches!(p.api_version, None | Some(1 | 2))
            && !p.transactions
            && !p.expand
            && !p.owner_funds
            && p.ctid.is_none()
            && p.transaction.is_none()
            && p.tx_hash.is_none()
            && p.min_ledger.is_none()
            && p.max_ledger.is_none()
            && p.streams.is_none()
            && !(info && p.binary),
        "invalidParams",
    )?;
    let id = match (&p.account, &p.account_root, info) {
        (Some(a), None, true) | (None, Some(a), false) => account::decode(a)?,
        _ => return Err("invalidParams".into()),
    };
    let (accounts, h) = {
        let mut state = lock(s)?;
        let accounts = state.accounts.clone().ok_or("notSupported")?;
        let (st, view) = available(&mut state, now)?;
        let n = lookup(st, &view, p)?;
        (
            accounts,
            RawLedgerHeader::try_from(st.header(n)?.wire_bytes().as_slice())?,
        )
    };
    let result = accounts
        .try_lock()
        .map_err(|_| "tooBusy")?
        .query(&h, id, info, p.binary);
    // Recheck even a proven absence if coverage changed during network I/O.
    let mut state = lock(s)?;
    let (st, view) = available(&mut state, now)?;
    let n = lookup(st, &view, p)?;
    require(st.header(n)?.hash() == h.hash(), "notReady")?;
    result
}
fn dispatch(
    s: &mut State,
    method: &str,
    p: Params,
    sub: Option<&mut Subscription>,
) -> Result<Value> {
    dispatch_with_clock(s, method, p, sub, now)
}
fn dispatch_with_clock(
    s: &mut State,
    method: &str,
    p: Params,
    sub: Option<&mut Subscription>,
    clock: impl Fn() -> Result<u32> + Copy,
) -> Result<Value> {
    require(
        matches!(p.api_version, None | Some(1 | 2))
            && !p.owner_funds
            && p.account.is_none()
            && p.account_root.is_none(),
        "invalidParams",
    )?;
    require(
        (p.streams.is_none() || matches!(method, "subscribe" | "unsubscribe"))
            && (p.tx_hash.is_none() || method == "transaction_entry")
            && ((p.transaction.is_none() && p.ctid.is_none()) || method == "tx")
            && (p.min_ledger.is_none() && p.max_ledger.is_none() || method == "tx")
            && (p.ledger_hash.is_none() && p.ledger_index.is_none()
                || matches!(
                    method,
                    "ledger" | "ledger_header" | "ledger_provenance" | "transaction_entry" | "tx"
                ))
            && (!p.transactions && !p.expand || method == "ledger")
            && (!p.binary
                || matches!(
                    method,
                    "ledger" | "transaction_entry" | "tx" | "subscribe" | "unsubscribe"
                )),
        "invalidParams",
    )?;
    if method == "version" {
        return Ok(if p.api_version == Some(2) {
            json!({"version":{"first":1,"last":2}})
        } else {
            json!({"version":{"first":"1.0.0","last":"1.0.0","good":"1.0.0"}})
        });
    }
    if method == "ping" {
        return Ok(json!({}));
    }
    if matches!(method, "server_info" | "server_state") {
        let mut info = json!({"build_version":concat!("XRPLite/",env!("CARGO_PKG_VERSION")),"network_id":s.network,"server_state":"disconnected","complete_ledgers":"empty","unanchored_peer_hint":null,"peer_hints":{}});
        if let Some(c) = &s.authority {
            let c = c.lock().map_err(|_| "notReady")?;
            let observed = Instant::now();
            if let Ok(upstream) = c.traffic.upstream.try_lock() {
                info["xrpld_release"] = upstream.info();
            }
            if let Some(st) = &s.native
                && !st.failed
                && let Some(risk) = st.majority_risk()
            {
                info["amendment_watch"] = json!({"unreviewed":risk.unreviewed,"malformed":risk.malformed,
                    "earliest":risk.earliest.map(|(since,id)|json!({"since":since,"id":hex(&id)})),
                    "parent_sequence":st.signing_time.and_then(|(n,_)| n.checked_sub(1))});
            }
            info["unanchored_peer_hint"] = c.hints.latest(observed).into();
            for (name, hint) in c.hints.recent(observed) {
                let mut detail = json!({
                    "seq": hint.seq,
                    "slot": hint.slot,
                    "age": observed.saturating_duration_since(hint.at).as_secs(),
                });
                if let Some(resolved) = hint.signer_resolved {
                    detail["signer_resolved"] = resolved.into();
                }
                info["peer_hints"][name] = detail;
            }
            info["peer_subnets"] = c.peers.diversity().into();
            if let Some(st) = &s.native {
                if let Some((n, _)) = st.target() {
                    info["backfill_target"] = n.into();
                    info["advertised_sources"] = c.peers.providers(n).into();
                }
                if let Some(n) = st.pending {
                    info["missing_ledgers"] = format!("{}-{}", st.through + 1, n - 1).into();
                }
            }
            let at = clock()?;
            info["server_state"] = if c.blocked || s.native.as_ref().is_some_and(|st| st.failed) {
                "halted"
            } else if c.peers.diversity() < 2 {
                "connecting"
            } else if let Some(reason) = c.list_wait_reason(at) {
                info["list_wait_reason"] = reason.into();
                info["list_refresh_age"] = c.last_refresh.and_then(|t| at.checked_sub(t)).into();
                info["list_max_age"] = c.freshness.into();
                "waiting_for_lists"
            } else {
                "syncing"
            }
            .into();
        }
        if let Ok((st, view)) = available(s, clock) {
            let r = &view.range;
            if *r.end() < st.through {
                info["deferred_ledgers"] = (st.through - *r.end()).into();
            }
            let n = *r.end();
            info["complete_ledgers"] = format!("{}-{n}", r.start()).into();
            // The collector can change between the two snapshots. Never
            // attach a validated tip to a response reporting a trust wait.
            if info["server_state"] == "syncing" && view.latest {
                let h = st.header(n)?;
                info["server_state"] = "tracking".into();
                let base = [st.signing_time, st.previous_signing_time]
                    .into_iter()
                    .flatten()
                    .find(|(seq, _)| *seq == n)
                    .map_or(h.close_time(), |(_, time)| time);
                info["validated_ledger"] =
                    json!({"seq":n,"hash":h.hash().to_string(),"age":view.at.saturating_sub(base)});
            } else if info["server_state"] == "disconnected" {
                info["server_state"] = "syncing".into()
            }
        }
        return Ok(if method == "server_info" {
            json!({"info":info})
        } else {
            json!({"state":info})
        });
    }
    require(
        matches!(
            method,
            "ledger_provenance"
                | "ledger_closed"
                | "ledger"
                | "ledger_header"
                | "tx"
                | "transaction_entry"
                | "subscribe"
                | "unsubscribe"
        ),
        "unknownCmd",
    )?;
    let (st, view) = available(s, clock)?;
    let tip = *view.range.end();
    match method {
        "ledger_provenance" => {
            let n = lookup(st, &view, &p)?;
            let anchor = st.support(n)?;
            Ok(json!({"ledger_index":n,"supporting_sequence":anchor,"direct_quorum":anchor==n}))
        }
        "ledger_closed" => {
            view.fresh()?;
            Ok(closed(st.header(tip)?))
        }
        "ledger_header" => {
            let n = lookup(st, &view, &p)?;
            let h = st.header(n)?;
            Ok(
                json!({"ledger_index":n,"ledger_hash":h.hash().to_string(),"ledger_data":hex(h.wire_bytes()),"ledger":details(h,p.api_version==Some(2))?,"validated":true}),
            )
        }
        "ledger" => {
            require(!p.expand || p.transactions, "invalidParams")?;
            let n = lookup(st, &view, &p)?;
            let h = st.header(n)?;
            let mut body = if p.binary {
                json!({"closed":true,"ledger_data":hex(h.wire_bytes())})
            } else {
                details(h, p.api_version == Some(2))?
            };
            let hash = h.hash().to_string();
            if p.transactions {
                body["transactions"] = Value::Array(transactions(st, n, &p, true)?)
            }
            Ok(json!({"ledger_index":n,"ledger_hash":hash,"validated":true,"ledger":body}))
        }
        "tx" | "transaction_entry" => transaction(st, &view, &p, method == "transaction_entry"),
        "subscribe" | "unsubscribe" => {
            let sub = sub.ok_or("unknownCmd")?;
            let enable = method == "subscribe";
            let streams = p.streams.ok_or("invalidParams")?;
            require(
                !streams.is_empty()
                    && streams
                        .iter()
                        .all(|t| matches!(t.as_str(), "ledger" | "transactions")),
                "invalidParams",
            )?;
            let tx = streams.iter().any(|t| t == "transactions");
            if enable {
                view.fresh()?;
            }
            if !sub.ledger && !sub.tx {
                sub.cursor = tip
            }
            if tx {
                sub.tx = enable;
                sub.v2 = p.api_version == Some(2);
                sub.binary = p.binary
            }
            if streams.iter().any(|t| t == "ledger") {
                sub.ledger = enable
            }
            Ok(if enable {
                closed(st.header(tip)?)
            } else {
                json!({})
            })
        }
        _ => Err("unknownCmd".into()),
    }
}
pub fn notifications(s: &Shared, sub: &mut Subscription) -> Result<Vec<Value>> {
    notifications_at(s, sub, now)
}
fn notifications_at(
    s: &Shared,
    sub: &mut Subscription,
    clock: impl FnOnce() -> Result<u32>,
) -> Result<Vec<Value>> {
    sub.waiting_at = None;
    if !sub.ledger && !sub.tx {
        return Ok(vec![]);
    }
    let mut state = lock(s)?;
    let (st, view) = available(&mut state, clock)?;
    sub.waiting_at = view.waiting.then_some(view.at);
    let r = &view.range;
    let n = *r.end();
    if view.waiting && !view.latest {
        return Ok(vec![]);
    }
    view.fresh()?;
    if n == sub.cursor {
        return Ok(vec![]);
    }
    let next = sub.cursor.checked_add(1).ok_or("gap")?;
    require(r.contains(&next), "gap")?;
    let mut events = Vec::new();
    let h = st.header(next)?;
    let mut info = closed(h);
    info["type"] = "ledgerClosed".into();
    let hash = h.hash().to_string();
    if sub.tx {
        let p = Params {
            binary: sub.binary,
            expand: true,
            api_version: (sub.binary || sub.v2).then_some(2),
            ..Default::default()
        };
        let rows = transactions(st, next, &p, false)?;
        require(rows.len() <= 4096, "tooBusy")?;
        for mut t in rows {
            let mut event = json!({"type":"transaction","ledger_index":next,"ledger_hash":hash,"validated":true,"status":"closed"});
            if sub.binary {
                event["tx_blob"] = t["tx_blob"].take();
                event["meta_blob"] = t["meta_blob"].take();
                event["hash"] = t["hash"].take()
            } else if sub.v2 {
                for key in ["tx_json", "meta", "hash", "close_time_iso"] {
                    event[key] = t[key].take();
                }
            } else {
                event["meta"] = t
                    .as_object_mut()
                    .and_then(|x| x.remove("metaData"))
                    .ok_or("notReady")?;
                event["transaction"] = t
            }
            events.push(event)
        }
    }
    if sub.ledger {
        events.push(info)
    }
    sub.cursor = next;
    Ok(events)
}
fn parse(raw: &[u8], ws: bool) -> Result<(String, Params, Option<Value>)> {
    require(raw.len() <= 8192, "tooBusy")?;
    if ws {
        let mut p: Params = serde_json::from_slice(raw)?;
        let id = p.id.take();
        Ok((p.command.take().ok_or("invalidParams")?, p, id))
    } else {
        let h: Http = serde_json::from_slice(raw)?;
        let mut args = h.params.unwrap_or_default();
        require(args.len() <= 1, "invalidParams")?;
        let p = args.pop().unwrap_or_default();
        require(p.command.is_none() && p.id.is_none(), "invalidParams")?;
        Ok((h.method, p, h.id))
    }
}
pub fn response(s: &Shared, raw: &[u8], sub: Option<&mut Subscription>, log: Log) -> Vec<u8> {
    let started = Instant::now();
    let mut action = "invalid";
    let mut outcome = "success";
    let ws = sub.is_some();
    let mut id = None;
    let result = (|| -> Result<Value> {
        let (method, p, i) = parse(raw, ws).map_err(|_| "invalidParams")?;
        id = i;
        action = match method.as_str() {
            "account_info" => "account_info",
            "ledger_entry" => "ledger_entry",
            "ping" => "ping",
            "version" => "version",
            "ledger_header" => "ledger_header",
            "server_info" => "server_info",
            "server_state" => "server_state",
            "ledger_closed" => "ledger_closed",
            "ledger" => "ledger",
            "tx" => "tx",
            "transaction_entry" => "transaction_entry",
            "subscribe" => "subscribe",
            "unsubscribe" => "unsubscribe",
            _ => "unknown",
        };
        if matches!(method.as_str(), "account_info" | "ledger_entry") {
            return account_query(s, &p, method == "account_info");
        }
        let mut state = lock(s)?;
        dispatch(&mut state, &method, p, sub)
    })();
    let mut out = match result {
        Ok(mut v) => {
            if ws {
                json!({"status":"success","result":v})
            } else {
                v["status"] = "success".into();
                json!({"result":v})
            }
        }
        Err(e) => {
            let code = e.to_string();
            outcome = match code.as_str() {
                "actNotFound" => "actNotFound",
                "entryNotFound" => "entryNotFound",
                "unknownCmd" => "unknownCmd",
                "notReady" => "notReady",
                "invalidParams" => "invalidParams",
                "lgrNotFound" => "lgrNotFound",
                "txnNotFound" => "txnNotFound",
                "noNetwork" => "noNetwork",
                "notSupported" => "notSupported",
                "tooBusy" => "tooBusy",
                _ => "unavailable",
            };
            let mut err = json!({"status":"error","error":outcome});
            let detail = match outcome {
                "actNotFound" => Some((19, "Account not found.")),
                "entryNotFound" => Some((98, "Entry not found.")),
                "tooBusy" => Some((9, "The server is too busy to help you now.")),
                "notReady" => Some((13, "Not ready to handle this request.")),
                "noNetwork" => Some((17, "Not synced to the network.")),
                "lgrNotFound" => Some((21, "Ledger not found.")),
                "txnNotFound" => Some((29, "Transaction not found.")),
                "invalidParams" => Some((31, "Invalid parameters.")),
                "unknownCmd" => Some((32, "Unknown method.")),
                "notSupported" => Some((75, "Operation not supported.")),
                _ => None,
            };
            if let Some((number, message)) = detail {
                err["error_code"] = number.into();
                err["error_message"] = message.into();
            }
            if ws { err } else { json!({"result":err}) }
        }
    };
    if let Some(i) = id {
        out["id"] = i
    }
    if ws {
        out["type"] = "response".into()
    }
    let reply = serde_json::to_vec(&out).unwrap_or_default();
    let transport = if ws { "WebSocket" } else { "HTTP" };
    log.event(
        Level::Debug,
        "RPC",
        format_args!(
            "{transport} {action} returned {outcome} ({} bytes in {} us)",
            reply.len(),
            started.elapsed().as_micros()
        ),
    );
    reply
}

#[cfg(test)]
fn fixture_state(dir: Option<&support::Paths>, age: u32) -> Shared {
    use std::sync::{Arc, Mutex};
    let (native, authority) = match dir {
        Some(d) => {
            let (chain, collector) = chain::rpc_fixture(d);
            (Some(chain), Some(Arc::new(Mutex::new(collector))))
        }
        None => (None, None),
    };
    Arc::new(Mutex::new(State {
        native,
        authority,
        metrics: false,
        optional_history: true,
        accounts: None,
        network: 0,
        max_age: age,
    }))
}
#[test]
fn peer_hints_are_diagnostic_only() {
    use telemetry::hints::{Hint, Source};
    let dir = support::Paths::new();
    let state = fixture_state(Some(&dir), u32::MAX);
    let mut s = lock(&state).unwrap();
    let before = dispatch(&mut s, "server_info", Params::default(), None).unwrap();
    assert_eq!(before["info"]["peer_hints"], json!({}));
    assert_eq!(before["info"]["unanchored_peer_hint"], Value::Null);
    {
        let mut c = s.authority.as_ref().unwrap().lock().unwrap();
        for (source, seq, signer_resolved) in [
            (Source::Status, 109_037_289, None),
            (Source::Validation, 109_037_290, None),
            (Source::Status, 583_130, None),
            (Source::Validation, 583_131, Some(false)),
        ] {
            let slot = c.hints.new_slot();
            c.hints.record(
                source,
                Hint {
                    seq,
                    slot,
                    at: Instant::now(),
                    signer_resolved,
                },
            );
        }
    }
    for (method, field) in [("server_info", "info"), ("server_state", "state")] {
        let reply = dispatch(&mut s, method, Params::default(), None).unwrap();
        let info = &reply[field];
        assert_eq!(info["validated_ledger"], before["info"]["validated_ledger"]);
        assert_eq!(info["server_state"], "tracking");
        assert_eq!(info["unanchored_peer_hint"], 109_037_290);
        let hints = &info["peer_hints"];
        assert_eq!(hints["status"]["seq"], 109_037_289);
        assert_eq!(hints["validation"]["seq"], 109_037_290);
        assert_eq!(hints["below_fingerprint_status"]["slot"], 3);
        assert_eq!(hints["below_fingerprint_status"]["seq"], 583_130);
        assert!(
            hints["below_fingerprint_status"]
                .get("signer_resolved")
                .is_none()
        );
        assert_eq!(
            hints["below_fingerprint_validation"]["signer_resolved"],
            false
        );
        assert!(hints["below_fingerprint_validation"]["age"].is_u64());
    }
}

#[test]
fn list_wait_preserves_history_and_withholds_latest() {
    let dir = support::Paths::new();
    let state = fixture_state(Some(&dir), u32::MAX);
    let mut s = lock(&state).unwrap();
    let authority = s.authority.clone().unwrap();
    let at = now().unwrap();
    let info = |s: &mut State| {
        dispatch(s, "server_info", Params::default(), None).unwrap()["info"].clone()
    };
    let before = info(&mut s);
    assert_eq!(before["server_state"], "tracking");
    {
        let mut c = authority.lock().unwrap();
        c.freshness = 60;
        c.last_refresh = Some(at - 61);
    }
    let reply = info(&mut s);
    assert_eq!(reply["server_state"], "waiting_for_lists");
    assert_eq!(reply["list_wait_reason"], "refresh_stale");
    assert_eq!(reply["list_refresh_age"], 61);
    assert_eq!(reply["list_max_age"], 60);
    assert_eq!(reply["complete_ledgers"], before["complete_ledgers"]);
    assert!(reply.get("validated_ledger").is_none());
    assert!(dispatch(&mut s, "ledger_closed", Params::default(), None).is_err());
    let p = Params {
        ledger_index: Some(json!(44)),
        ..Params::default()
    };
    assert!(dispatch(&mut s, "ledger", p, None).is_ok());
    authority.lock().unwrap().refreshed_at(at).unwrap();
    s.max_age = 1;
    assert_eq!(info(&mut s)["server_state"], "syncing");
    s.max_age = u32::MAX;
    let ready = info(&mut s);
    assert_eq!(ready["validated_ledger"], before["validated_ledger"]);
    assert!(ready.get("list_wait_reason").is_none());
}

#[test]
fn historical() {
    let dir = support::Paths::new();
    let state = fixture_state(Some(&dir), 30);
    let log = Log { level: Level::Warn };
    let call = |method: &str, p: Value| -> Value {
        serde_json::from_slice(&response(
            &state,
            json!({"method":method,"params":[p]}).to_string().as_bytes(),
            None,
            log,
        ))
        .unwrap()
    };
    assert_eq!(
        call("ledger_provenance", json!({"ledger_index":44}))["result"]["supporting_sequence"],
        44
    );
    for denied in [
        "submit",
        "submit_multisigned",
        "sign",
        "sign_for",
        "simulate",
        "wallet_propose",
        "validation_create",
        "ledger_accept",
        "stop",
        "admin",
    ] {
        assert_eq!(call(denied, json!({}))["result"]["error"], "unknownCmd");
        let mut sub = Subscription::default();
        let reply: Value = serde_json::from_slice(&response(
            &state,
            json!({"command":denied}).to_string().as_bytes(),
            Some(&mut sub),
            log,
        ))
        .unwrap();
        assert_eq!(reply["error"], "unknownCmd");
    }
    let a = "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh";
    assert_eq!(
        call("account_info", json!({"account":a}))["result"]["error"],
        "notSupported"
    );
    assert_eq!(
        call("ledger_entry", json!({"account_root":"wrong"}))["result"]["error"],
        "invalidParams"
    );
    for bad in [
        json!({"ledger_hash":"invalid"}),
        json!({"ledger_index":"+44"}),
        json!({"ledger_index":4294967296_u64}),
    ] {
        assert_eq!(call("ledger", bad)["result"]["error"], "invalidParams");
    }
    let raw = call(
        "ledger",
        json!({"ledger_index":44,"binary":true,"api_version":2,"transactions":true,"expand":true}),
    );
    assert!(
        xrplite::ingest::compare_body(raw.to_string().as_bytes(), 44).is_ok(),
        "{raw}"
    );
    let expanded = call(
        "ledger",
        json!({"ledger_index":"44","transactions":true,"expand":true,"owner_funds":false}),
    );
    assert_eq!(expanded["result"]["validated"], true);
    let v2 = call(
        "ledger",
        json!({"ledger_index":44,"transactions":true,"expand":true,"api_version":2}),
    );
    assert_eq!(v2["result"]["ledger"]["ledger_index"], 44);
    assert_eq!(
        v2["result"]["ledger"]["close_time_iso"],
        "2026-12-16T23:00:20Z"
    );
    assert_eq!(
        v2["result"]["ledger"]["close_time_human"],
        "2026-Dec-16 23:00:20 UTC"
    );
    assert_eq!(expanded["result"]["ledger"]["ledger_index"], "44");
    for r in [&raw, &expanded, &v2] {
        assert!(
            r["result"]["ledger"]["transactions"]
                .as_array()
                .unwrap()
                .windows(2)
                .all(|w| w[0]["hash"].as_str() < w[1]["hash"].as_str())
        );
    }
    let row = &v2["result"]["ledger"]["transactions"][0];
    assert_eq!(
        row["hash"],
        raw["result"]["ledger"]["transactions"][0]["hash"]
    );
    assert!(row["tx_json"].is_object() && row["meta"].is_object());
    assert_eq!(
        call("ledger_header", json!({"ledger_index":44}))["result"]["ledger_data"],
        raw["result"]["ledger"]["ledger_data"]
    );
    assert_eq!(
        call("version", json!({"api_version":2}))["result"]["version"],
        json!({"first":1,"last":2})
    );
    assert_eq!(
        call("version", json!({"api_version":3}))["result"]["error_code"],
        31
    );
    let id = &raw["result"]["ledger"]["transactions"][0]["hash"];
    assert!(id.is_string());
    let locator = call("tx", json!({"ctid":"C000002C00000000","binary":true}));
    assert_eq!(locator["result"]["hash"], *id, "{locator}");
    assert_eq!(
        call("tx", json!({"ctid":"C000002C00000002","binary":true}))["result"]["error"],
        "invalidParams"
    );
    assert_eq!(
        call(
            "tx",
            json!({"transaction":id,"binary":true,"api_version":2})
        )["result"]["hash"],
        *id
    );
    assert_eq!(
        call("transaction_entry", json!({"tx_hash":id,"ledger_index":44}))["result"]["status"],
        "success"
    );
    for index in [json!(41), json!("validated"), json!("current")] {
        let e = call("ledger", json!({"ledger_index":index}));
        assert_eq!(e["result"]["status"], "error");
        assert!(e["result"].get("validated").is_none())
    }
    let mut sub = Subscription::default();
    let raw =
        br#"{"id":1,"command":"subscribe","streams":["ledger","transactions"],"binary":true}"#;
    lock(&state).unwrap().max_age = u32::MAX;
    let reply: Value = serde_json::from_slice(&response(&state, raw, Some(&mut sub), log)).unwrap();
    assert_eq!(reply["status"], "success");
    sub.cursor = 43;
    let events = notifications(&state, &mut sub).unwrap();
    assert_eq!(events.last().unwrap()["type"], "ledgerClosed");
    assert_eq!(events[0]["hash"], *id);
}

// The requests in the public reference are the inputs. Expected ledger
// values come from the independent signed fixture, not the RPC encoder.

#[test]
fn documented_requests() {
    let f = support::rpc_data();
    let dir = support::Paths::new();
    let tip = 41 + f["headers"].as_array().unwrap().len() as u32;
    let offline = fixture_state(None, u32::MAX);
    let state = fixture_state(Some(&dir), u32::MAX);
    let log = Log { level: Level::Warn };
    let mut sub = Subscription::default();
    let mut ids = std::collections::BTreeSet::new();
    let mut replies = 0;
    let halted_path = support::Paths::new();
    let halted = fixture_state(Some(&halted_path), 30);
    lock(&halted)
        .unwrap()
        .authority
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .blocked = true;
    for block in include_str!("../../../docs/rpc-api.md")
        .split("```jsonl\n")
        .skip(1)
    {
        for raw in block.split_once("```").unwrap().0.lines() {
            let req: Value = serde_json::from_str(raw).unwrap();
            if req.get("method").is_none() && req.get("command").is_none() {
                let (node, request, ws) = match req["id"].as_u64().unwrap() {
                    1 => (&offline, json!({"method":"ping","id":1}), false),
                    2 => (&offline, json!({"method":"ledger","id":2}), false),
                    3 => (&state, json!({"command":"ping","id":3}), true),
                    4 => (&halted, json!({"command":"ledger","id":4}), true),
                    _ => panic!("missing response fixture"),
                };
                let mut subscription = Subscription::default();
                let actual: Value = serde_json::from_slice(&response(
                    node,
                    request.to_string().as_bytes(),
                    ws.then_some(&mut subscription),
                    log,
                ))
                .unwrap();
                assert_eq!(actual, req);
                replies += 1;
                continue;
            }
            let id = req["id"].as_str().unwrap();
            assert!(ids.insert(id.to_owned()));
            let ws = req.get("command").is_some();
            let request = |s: &Shared, subscription: &mut Subscription| -> Value {
                let v: Value = serde_json::from_slice(&response(
                    s,
                    raw.as_bytes(),
                    ws.then_some(subscription),
                    log,
                ))
                .unwrap();
                assert_eq!(v["id"], id);
                if ws {
                    assert_eq!(v["type"], "response")
                }
                v
            };
            let empty = request(&offline, &mut Subscription::default());
            let status = if ws { &empty } else { &empty["result"] };
            match id {
                "ping" | "info" | "state" => assert_eq!(status["status"], "success"),
                "unsupported" => assert_eq!(status["error"], "unknownCmd"),
                _ => assert_eq!(status["error"], "noNetwork", "{id}"),
            }
            let reply = request(&state, &mut sub);
            let result = &reply["result"];
            let status = if ws { &reply } else { result };
            if !matches!(id, "bad" | "unsupported") {
                assert_eq!(status["status"], "success", "{id}")
            }
            let tx = &f["headers"][2]["raw"][0];
            match id {
                "ping" => assert_eq!(result, &json!({"status":"success"})),
                "info" => assert_eq!(result["info"]["complete_ledgers"], format!("42-{tip}")),
                "state" => assert_eq!(result["state"]["validated_ledger"]["seq"], tip),
                "closed" | "latest" => assert_eq!(result["ledger_index"], tip),
                "ids" => assert_eq!(result["ledger"]["transactions"][0], tx["hash"]),
                "pairs" => {
                    let mut expected = tx.clone();
                    expected["ctid"] = "C000002C00000000".into();
                    assert_eq!(result["ledger"]["transactions"][0], expected);
                }
                "expanded" => assert_eq!(result["ledger"]["transactions"][0]["hash"], tx["hash"]),
                "tx" => assert_eq!(result["meta_blob"], tx["meta_blob"]),
                "entry" => assert_eq!(result["tx"], tx["tx_blob"]),
                "start" => {
                    assert_eq!(sub.cursor, tip);
                    assert!(sub.binary && sub.ledger && sub.tx);
                }
                "stop" => assert!(!sub.tx && !sub.ledger),
                "bad" => assert_eq!(status["error"], "invalidParams"),
                "unsupported" => assert_eq!(status["error"], "unknownCmd"),
                _ => panic!("missing expectation for request {id}"),
            }
        }
    }
    assert_eq!(ids.len(), 14);
    assert_eq!(replies, 4);
}
pub(crate) mod account;
pub(crate) mod expand;
pub(crate) mod server;

#[test]
fn future_close_preserves_cursor_without_publishing() {
    let dir = support::Paths::new();
    let state = fixture_state(Some(&dir), 30);
    let (n, close) = {
        let mut guard = lock(&state).unwrap();
        let (st, view) = available(&mut guard, now).unwrap();
        let n = *view.range.end();
        (n, st.header(n).unwrap().close_time())
    };
    lock(&state)
        .unwrap()
        .authority
        .as_ref()
        .unwrap()
        .lock()
        .unwrap()
        .last_refresh = Some(close - 10);
    let mut sub = Subscription {
        ledger: true,
        cursor: n - 1,
        ..Default::default()
    };
    for ahead in [5, 2, 1] {
        assert!(
            notifications_at(&state, &mut sub, || Ok(close - ahead))
                .unwrap()
                .is_empty()
        );
        assert_eq!(sub.cursor, n - 1);
        assert_eq!(sub.waiting_at, Some(close - ahead));
    }
    assert!(notifications_at(&state, &mut sub, || Ok(close - 6)).is_err());
    assert!(notifications_at(&state, &mut sub, || Ok(close + 31)).is_err());
    lock(&state).unwrap().native.as_mut().unwrap().pending = Some(n + 1);
    assert!(notifications_at(&state, &mut sub, || Ok(close - 1)).is_err());
    lock(&state).unwrap().native.as_mut().unwrap().pending = None;
    let events = notifications_at(&state, &mut sub, || Ok(close)).unwrap();
    assert_eq!(sub.waiting_at, None);
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["ledger_index"], n);
    assert_eq!(sub.cursor, n);
    assert!(
        notifications_at(&state, &mut sub, || Ok(close + 1))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn compact_ids_follow_metadata_in_all_ledger_projections() {
    let dir = support::Paths::new();
    let (mut st, _) = chain::rpc_fixture(&dir);
    let mut reference = Vec::new();
    for (v, binary) in [(1, false), (2, false), (1, true), (2, true)] {
        let rows = transactions(
            &mut st,
            43,
            &Params {
                expand: true,
                binary,
                api_version: Some(v),
                ..Params::default()
            },
            true,
        )
        .unwrap();
        assert_eq!(rows.len(), 83);
        if reference.is_empty() {
            for row in &rows {
                let i = row["metaData"]["TransactionIndex"].as_u64().unwrap();
                reference.push(format!("C000002B{i:04X}0000"));
            }
            assert!(reference.windows(2).any(|w| w[0] > w[1]));
        }
        for (row, expected) in rows.iter().zip(&reference) {
            assert_eq!(row["ctid"], expected.as_str());
            assert!(row["tx_json"].get("ctid").is_none());
        }
    }
}

#[test]
fn low_latency_requires_an_already_signed_direct_tip() {
    let dir = support::Paths::new();
    let state = fixture_state(Some(&dir), 30);
    let mut s = lock(&state).unwrap();
    let c = s.authority.clone().unwrap();
    let close = s.native.as_ref().unwrap().header(49).unwrap().close_time();
    let at = close - 2;
    {
        let mut c = c.lock().unwrap();
        c.tuning = live::Tuning::LOW_LATENCY;
        c.last_refresh = Some(close - 20);
        c.last_event = close - 3;
    }
    let tip = |s: &mut State, clock| {
        let view = available(s, || Ok(clock)).unwrap().1;
        (*view.range.end(), view.latest, view.waiting)
    };
    for invalid in [
        None,
        Some((48, at)),
        Some((49, at + 1)),
        Some((49, close - 6)),
    ] {
        s.native.as_mut().unwrap().signing_time = invalid;
        assert_eq!(tip(&mut s, at), (48, true, true));
    }
    s.native.as_mut().unwrap().signing_time = Some((49, close - 5));
    assert_eq!(tip(&mut s, close - 3), (48, true, true));
    assert_eq!(tip(&mut s, at), (49, true, false));
    c.lock().unwrap().last_event = at + 1;
    assert_eq!(tip(&mut s, at), (48, true, true));
    c.lock().unwrap().last_event = at;
    s.native.as_mut().unwrap().pending = Some(51);
    assert_eq!(tip(&mut s, at), (48, false, false));
    s.native.as_mut().unwrap().pending = None;
    c.lock().unwrap().refreshed = false;
    assert_eq!(tip(&mut s, at), (48, false, false));
    c.lock().unwrap().refreshed = true;
    s.max_age = 8;
    assert_eq!(tip(&mut s, at), (48, true, true));
    s.max_age = 30;
    s.native.as_mut().unwrap().signing_time = Some((49, at));
    let info =
        dispatch_with_clock(&mut s, "server_info", Params::default(), None, || Ok(at)).unwrap();
    assert_eq!(info["info"]["validated_ledger"]["seq"], 49);
    assert_eq!(info["info"]["validated_ledger"]["age"], 0);
    assert_eq!(info["info"]["complete_ledgers"], "42-49");
    assert!(info["info"].get("deferred_ledgers").is_none());
    let ledger =
        dispatch_with_clock(&mut s, "ledger_closed", Params::default(), None, || Ok(at)).unwrap();
    assert_eq!(ledger["ledger_time"], close);
    drop(s);
    let mut sub = Subscription {
        ledger: true,
        cursor: 48,
        ..Default::default()
    };
    let events = notifications_at(&state, &mut sub, || Ok(at)).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!(events[0]["ledger_index"], 49);
    assert_eq!(events[0]["ledger_time"], close);
    assert_eq!(sub.waiting_at, None);
    assert!(
        notifications_at(&state, &mut sub, || Ok(close))
            .unwrap()
            .is_empty()
    );
}

#[test]
fn rpc_keeps_only_a_recent_direct_parent_until_due() {
    let dir = support::Paths::new();
    let state = fixture_state(Some(&dir), 30);
    let mut s = lock(&state).unwrap();
    let c = s.authority.clone().unwrap();
    let st = s.native.as_mut().unwrap();
    let close = st.header(49).unwrap().close_time();
    let hash = st.header(49).unwrap().hash().to_string();
    st.previous_signing_time = Some((48, close - 8));
    st.signing_time = Some((49, close - 1));
    c.lock().unwrap().last_refresh = Some(close - 20);
    let call = |state: &mut State, method: &str, p: Params, at| {
        dispatch_with_clock(state, method, p, None, || Ok(at))
    };
    let current = || Params {
        ledger_index: Some(json!("validated")),
        ..Default::default()
    };
    for ahead in [5, 2, 1] {
        let at = close - ahead;
        let reply = call(&mut s, "server_info", Params::default(), at).unwrap();
        let info = &reply["info"];
        assert_eq!(info["server_state"], "tracking");
        assert_eq!(info["validated_ledger"]["seq"], 48);
        assert_eq!(info["validated_ledger"]["age"], 8 - ahead);
        assert_eq!(info["complete_ledgers"], "42-48");
        assert_eq!(info["deferred_ledgers"], 1);
        let scan = Params {
            transaction: Some("00".repeat(32)),
            min_ledger: Some(48),
            max_ledger: Some(49),
            ..Default::default()
        };
        assert_eq!(
            call(&mut s, "tx", scan, at).unwrap_err().to_string(),
            "invalidParams"
        );
        for method in [
            "ledger",
            "ledger_header",
            "ledger_closed",
            "ledger_provenance",
        ] {
            assert_eq!(
                call(
                    &mut s,
                    method,
                    if method == "ledger_closed" {
                        Params::default()
                    } else {
                        current()
                    },
                    at
                )
                .unwrap()["ledger_index"],
                48
            );
        }
        for selector in [
            Params {
                ledger_index: Some(json!(49)),
                ..Default::default()
            },
            Params {
                ledger_hash: Some(hash.clone()),
                ..Default::default()
            },
        ] {
            assert!(call(&mut s, "ledger", selector, at).is_err());
        }
    }
    let mut sub = Subscription::default();
    let p = Params {
        streams: Some(vec!["ledger".into()]),
        ..Default::default()
    };
    let reply =
        dispatch_with_clock(&mut s, "subscribe", p, Some(&mut sub), || Ok(close - 1)).unwrap();
    assert_eq!(reply["ledger_index"], 48);
    assert_eq!(sub.cursor, 48);
    let due = call(&mut s, "server_info", Params::default(), close).unwrap();
    assert_eq!(due["info"]["validated_ledger"]["seq"], 49);
    assert!(due["info"].get("deferred_ledgers").is_none());
    let denied = |state: &mut State, at| assert!(call(state, "ledger", current(), at).is_err());
    denied(&mut s, close - 6);
    denied(&mut s, close + 31);
    s.max_age = 1;
    denied(&mut s, close - 1);
    s.max_age = 30;
    s.native.as_mut().unwrap().pending = Some(51);
    denied(&mut s, close - 1);
    s.native.as_mut().unwrap().pending = None;
    s.native.as_mut().unwrap().repair.insert(48);
    denied(&mut s, close - 1);
    s.native.as_mut().unwrap().repair.clear();
    s.native.as_mut().unwrap().failed = true;
    denied(&mut s, close);
    let reply = call(&mut s, "server_info", Params::default(), close).unwrap();
    assert_eq!(reply["info"]["complete_ledgers"], "empty");
    assert!(reply["info"].get("validated_ledger").is_none());
    s.native.as_mut().unwrap().failed = false;
    c.lock().unwrap().refreshed = false;
    denied(&mut s, close - 1);
    c.lock().unwrap().refreshed = true;
    c.lock().unwrap().blocked = true;
    denied(&mut s, close - 1);
}

#[test]
fn reconnect_requires_explicit_reconciliation() {
    let dir = support::Paths::new();
    let state = fixture_state(Some(&dir), u32::MAX);
    let subscribe = |sub: &mut Subscription| -> Value {
        serde_json::from_slice(&response(
            &state,
            br#"{"command":"subscribe","streams":["ledger"]}"#,
            Some(sub),
            Log { level: Level::Warn },
        ))
        .unwrap()
    };
    lock(&state).unwrap().chain().unwrap().through = 43;
    let mut original = Subscription::default();
    assert_eq!(subscribe(&mut original)["result"]["ledger_index"], 43);
    lock(&state).unwrap().chain().unwrap().through = 45;
    let mut reconnect = Subscription::default();
    assert_eq!(subscribe(&mut reconnect)["result"]["ledger_index"], 45);
    assert!(notifications(&state, &mut reconnect).unwrap().is_empty());
    for seq in 44..=45 {
        let mut s = lock(&state).unwrap();
        let explicit = dispatch(
            &mut s,
            "ledger",
            Params {
                ledger_index: Some(json!(seq)),
                ..Default::default()
            },
            None,
        )
        .unwrap();
        drop(s);
        let events = notifications(&state, &mut original).unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0]["ledger_hash"], explicit["ledger_hash"]);
    }
    assert!(notifications(&state, &mut original).unwrap().is_empty());
    original.cursor = 40;
    assert!(notifications(&state, &mut original).is_err());
    assert_eq!(original.cursor, 40);
    lock(&state).unwrap().chain().unwrap().failed = true;
    assert!(!ready(&mut lock(&state).unwrap()));
    assert!(notifications(&state, &mut reconnect).is_err());
}
