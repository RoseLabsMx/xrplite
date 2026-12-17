//! Opt-in exact AccountRoot lookup. No network operation holds the store lock.
use crate::*;
use serde_json::{Value, json};
use sha2::Sha256;
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex},
};
use xrplite::{LedgerHash, RawLedgerHeader, protocol::Object};
type Id = [u8; 20];
type Key = [u8; 32];
pub type Shared = Arc<Mutex<Service>>;
struct Entry {
    ledger: LedgerHash,
    key: Key,
    object: Option<Vec<u8>>,
}
pub struct Service {
    routes: worker::Routes,
    cache: VecDeque<Entry>,
    next: Instant,
}
fn checksum(payload: &[u8]) -> [u8; 4] {
    let h = Sha256::digest(Sha256::digest(payload));
    [h[0], h[1], h[2], h[3]]
}
pub fn address(id: &[u8]) -> Result<String> {
    require(id.len() == 20, "invalid account")?;
    let mut v = vec![0];
    v.extend_from_slice(id);
    v.extend(checksum(&v));
    Ok(bs58::encode(v)
        .with_alphabet(bs58::Alphabet::RIPPLE)
        .into_string())
}
pub fn decode(s: &str) -> Result<Id> {
    require((25..=35).contains(&s.len()), "invalidParams")?;
    let v = bs58::decode(s)
        .with_alphabet(bs58::Alphabet::RIPPLE)
        .into_vec()
        .map_err(|_| "invalidParams")?;
    require(
        v.len() == 25 && v[0] == 0 && checksum(&v[..21]) == v[21..],
        "invalidParams",
    )?;
    Ok(v[1..21].try_into()?)
}
pub fn key(id: &Id) -> Key {
    let mut h = Sha512::new();
    h.update(b"\0a");
    h.update(id);
    let mut key = [0; 32];
    key.copy_from_slice(&h.finalize()[..32]);
    key
}
pub fn project(obj: &Object<'_>) -> Result<Value> {
    let mut json = json!({});
    for field in obj.fields() {
        let v = field.value();
        json[field.name()] = match field.tag().0 {
            1 if field.name() == "LedgerEntryType" => "AccountRoot".into(),
            2 => u32::from_be_bytes(v.try_into()?).into(),
            4 | 5 | 7 => hex(v).into(),
            6 if field.name() == "Balance" => {
                let word = u64::from_be_bytes(v.try_into()?);
                let drops = word.checked_sub(1 << 62).ok_or("negative balance")?;
                require(drops <= 100_000_000_000_000_000, "bad XRP amount")?;
                drops.to_string().into()
            }
            8 => address(v)?.into(),
            16 => v[0].into(),
            _ => return Err("notSupported".into()),
        };
    }
    Ok(json)
}
impl Service {
    pub fn new(routes: worker::Routes) -> Shared {
        Arc::new(Mutex::new(Self {
            routes,
            cache: VecDeque::new(),
            next: Instant::now(),
        }))
    }
    pub fn query(
        &mut self,
        h: &RawLedgerHeader,
        id: Id,
        info: bool,
        binary: bool,
    ) -> Result<Value> {
        let ledger = h.hash();
        let key = key(&id);
        let object = if let Some(e) = self
            .cache
            .iter()
            .find(|e| e.ledger == ledger && e.key == key)
        {
            e.object.clone()
        } else {
            require(Instant::now() >= self.next, "tooBusy")?;
            self.next = Instant::now() + Duration::from_secs(10);
            let object = self
                .routes
                .peer(|s| acquire::state_object(s, h, key))
                .map_err(|_| "notReady")?;
            self.next = Instant::now() + Duration::from_secs(1);
            if self.cache.len() == 64 {
                self.cache.pop_front();
            }
            self.cache.push_back(Entry {
                ledger,
                key,
                object: object.clone(),
            });
            object
        };
        let bytes = object.ok_or(if info { "actNotFound" } else { "entryNotFound" })?;
        let obj = Object::decode(&bytes)?;
        require(
            obj.entry_type()? == "AccountRoot"
                && obj.get("Account").is_some_and(|f| f.value() == id),
            "account proof mismatch",
        )?;
        let mut out =
            json!({"ledger_hash":ledger.to_string(),"ledger_index":h.sequence(),"validated":true});
        let index = hex(&key);
        if info {
            out["account_data"] = project(&obj)?;
            out["account_data"]["index"] = index.into();
        } else {
            out["index"] = index.clone().into();
            if binary {
                out["node_binary"] = hex(&bytes).into();
            } else {
                out["node"] = project(&obj)?;
                out["node"]["index"] = index.into();
            }
        }
        Ok(out)
    }
}
#[test]
fn genesis_account_key() {
    let s = "rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTh";
    let id = decode(s).unwrap();
    assert_eq!(address(&id).unwrap(), s);
    assert_eq!(
        hex(&key(&id)),
        "2B6AC232AA4C4BE41BF49D2459FA4A0347E1B543A4C92FCEE0821C0201E2E9A8"
    );
    assert!(decode("rHb9CJAWyB4rj91VRWn96DkukG4bwdtyTx").is_err());
}
