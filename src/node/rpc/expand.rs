//! Checked wire projection for read-only replies. No floating point amounts.
use crate::*;
use serde_json::{Value, json};
use xrplite::{TransactionId, protocol::*};
fn currency(raw: &[u8]) -> Result<String> {
    require(raw.len() == 20, "currency length")?;
    if raw == [0; 20] {
        return Ok("XRP".into());
    }
    let iso = &raw[12..15];
    if raw[..12] == [0; 12]
        && raw[15..] == [0; 5]
        && iso != b"XRP"
        && iso
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || b"<>(){}[]|?!@#$%^&*".contains(c))
    {
        return Ok(std::str::from_utf8(iso)?.into());
    }
    Ok(hex(raw))
}
fn amount(v: &[u8]) -> Result<Value> {
    let word = u64::from_be_bytes(v.get(..8).ok_or("amount")?.try_into()?);
    let sign = if word & (1 << 62) == 0 { "-" } else { "" };
    match v.len() {
        8 => Ok(format!("{sign}{}", word & ((1 << 61) - 1)).into()),
        33 => Ok(
            json!({"value":format!("{sign}{}",u64::from_be_bytes(v[1..9].try_into()?)),"mpt_issuance_id":hex(&v[9..])}),
        ),
        48 => {
            let m = word & ((1 << 54) - 1);
            let e = ((word >> 54) & 255) as i32 - 97;
            let value = if word == 1 << 63 {
                "0".to_owned()
            } else {
                require(
                    (1_000_000_000_000_000..=9_999_999_999_999_999).contains(&m)
                        && (-96..=80).contains(&e),
                    "iou range",
                )?;
                if e == 0 {
                    format!("{sign}{m}")
                } else if !(-25..=-5).contains(&e) {
                    format!("{sign}{m}e{e}")
                } else {
                    let scale = (-e) as usize;
                    let mut t = format!("{m:0width$}", width = scale + 1);
                    t.insert(t.len() - scale, '.');
                    format!("{sign}{}", t.trim_end_matches('0').trim_end_matches('.'))
                }
            };
            Ok(
                json!({"value":value,"issuer":account::address(&v[28..])?,"currency":currency(&v[8..28])?}),
            )
        }
        _ => Err("notSupported".into()),
    }
}
#[test]
fn path_currency_has_only_numeric_type() {
    let mut raw = [0; 22];
    raw[0] = 16;
    assert_eq!(
        paths(&raw).unwrap(),
        json!([[{"type":16,"currency":"XRP"}]])
    );
}
fn paths(mut raw: &[u8]) -> Result<Value> {
    let mut result = Vec::new();
    let mut steps = Vec::new();
    while let Some((&t, tail)) = raw.split_first() {
        raw = tail;
        if matches!(t, 0 | 255) {
            result.push(Value::Array(std::mem::take(&mut steps)));
            continue;
        }
        let mut node = json!({"type":t});
        for (bit, name) in [
            (1, "account"),
            (16, "currency"),
            (32, "issuer"),
            (64, "mpt_issuance_id"),
        ] {
            if t & bit == 0 {
                continue;
            }
            let v = raw
                .split_off(..if bit == 64 { 24 } else { 20 })
                .ok_or("short step")?;
            node[name] = match bit {
                16 => currency(v)?,
                64 => hex(v),
                _ => account::address(v)?,
            }
            .into()
        }
        steps.push(node);
    }
    Ok(result.into())
}
// STNumber uses the large scale. Normalize with integers, never binary floats.
fn number(v: &[u8]) -> Result<String> {
    let signed = i64::from_be_bytes(v.get(..8).ok_or("number")?.try_into()?);
    let mut e = i32::from_be_bytes(v[8..].try_into()?);
    if signed == 0 {
        return Ok("0".into());
    }
    let sign = if signed < 0 { "-" } else { "" };
    let mut m = signed.unsigned_abs();
    while m < 1_000_000_000_000_000_000 {
        m *= 10;
        e = e.checked_sub(1).ok_or("notSupported")?;
    }
    require((-32768..=32768).contains(&e), "notSupported")?;
    if e == 0 {
        return Ok(format!("{sign}{m}"));
    }
    if !(-28..=-8).contains(&e) {
        while m.is_multiple_of(10) && e < 32768 {
            m /= 10;
            e += 1;
        }
        return Ok(if e == 0 {
            format!("{sign}{m}")
        } else {
            format!("{sign}{m}e{e}")
        });
    }
    let scale = (-e) as usize;
    let mut s = format!("{m:0width$}", width = scale + 1);
    s.insert(s.len() - scale, '.');
    Ok(format!(
        "{sign}{}",
        s.trim_end_matches('0').trim_end_matches('.')
    ))
}

fn issue(raw: &mut &[u8]) -> Result<Value> {
    let currency_or_id = raw.split_off(..20).ok_or("notSupported")?;
    if currency_or_id == [0; 20] {
        return Ok(json!({"currency":"XRP"}));
    }
    let issuer = raw.split_off(..20).ok_or("notSupported")?;
    if issuer[..19] == [0; 19] && issuer[19] == 1 {
        let seq = u32::from_le_bytes(raw.split_off(..4).ok_or("notSupported")?.try_into()?);
        return Ok(json!({"mpt_issuance_id":format!("{seq:08X}{}",hex(currency_or_id))}));
    }
    require(issuer != [0; 20], "notSupported")?;
    Ok(json!({"currency":currency(currency_or_id)?,"issuer":account::address(issuer)?}))
}
fn asset(mut data: &[u8], bridge: bool) -> Result<Value> {
    let result = if bridge {
        let mut o = json!({});
        for side in ["LockingChain", "IssuingChain"] {
            let door = data.split_off(..21).ok_or("notSupported")?;
            require(door[0] == 20, "notSupported")?;
            o[format!("{side}Door")] = account::address(&door[1..])?.into();
            o[format!("{side}Issue")] = issue(&mut data)?;
        }
        o
    } else {
        issue(&mut data)?
    };
    require(data.is_empty(), "notSupported")?;
    Ok(result)
}
fn issuance(m: &Value) -> Result<String> {
    let mut nodes = m["AffectedNodes"]
        .as_array()
        .ok_or("notSupported")?
        .iter()
        .map(|v| &v["CreatedNode"])
        .filter(|v| v["LedgerEntryType"] == "MPTokenIssuance");
    let fields = &nodes.next().ok_or("notSupported")?["NewFields"];
    require(nodes.next().is_none(), "notSupported")?;
    let seq = u32::try_from(fields["Sequence"].as_u64().ok_or("notSupported")?)?;
    let issuer = account::decode(fields["Issuer"].as_str().ok_or("notSupported")?)?;
    Ok(format!("{seq:08X}{}", hex(&issuer)))
}
#[test]
fn additional_types() {
    let mut mpt = vec![0xab; 20];
    mpt.extend([0; 19]);
    mpt.extend([1, 4, 3, 2, 1]);
    assert_eq!(
        asset(&mpt, false).unwrap()["mpt_issuance_id"],
        "01020304ABABABABABABABABABABABABABABABABABABABAB"
    );
    let mut bridge = vec![20];
    bridge.extend([0; 40]);
    bridge.push(20);
    bridge.extend([0xab; 20]);
    bridge.extend(mpt);
    let b = asset(&bridge, true).unwrap();
    assert_eq!(b["LockingChainIssue"], json!({"currency":"XRP"}));
    let meta = json!({"AffectedNodes":[{"CreatedNode":{"LedgerEntryType":"MPTokenIssuance","NewFields":{"Sequence":16909060,"Issuer":b["IssuingChainDoor"]}}}]});
    assert_eq!(
        issuance(&meta).unwrap(),
        b["IssuingChainIssue"]["mpt_issuance_id"]
    );
    bridge.pop();
    assert!(asset(&bridge, true).is_err());
    for (m, e, s) in [
        (-123i64, -2i32, "-1.23"),
        (1, -10, "0.0000000001"),
        (1, -11, "1e-11"),
        (123, 12, "123e12"),
        (0, i32::MIN, "0"),
    ] {
        let mut v = m.to_be_bytes().to_vec();
        v.extend(e.to_be_bytes());
        assert_eq!(number(&v).unwrap(), s);
    }
}
// xrpld numbers transaction permissions from one. Unknown values stay numeric.
fn permission_value(code: u32) -> Value {
    let name = granular_permission_name(code)
        .or_else(|| transaction_name(u16::try_from(code.checked_sub(1)?).ok()?));
    name.map_or_else(|| code.into(), Value::from)
}

fn object(fields: &[Field<'_>]) -> Result<Value> {
    let mut o = json!({});
    for f in fields {
        let v = f.value();
        let name = f.name();
        let small = || -> Result<u16> { Ok(u16::from_be_bytes(v.try_into()?)) };
        let value = match f.tag().0 {
            1 => match name {
                "TransactionType" => transaction_name(small()?).ok_or("notSupported")?.into(),
                "LedgerEntryType" => entry_name(small()?).ok_or("notSupported")?.into(),
                _ => small()?.into(),
            },
            2 if name == "PermissionValue" => permission_value(u32::from_be_bytes(v.try_into()?)),
            2 => u32::from_be_bytes(v.try_into()?).into(),
            3 => {
                let n = u64::from_be_bytes(v.try_into()?);
                if matches!(f.tag().1, 24 | 25 | 26 | 29 | 32) {
                    n.to_string()
                } else {
                    format!("{n:x}")
                }
                .into()
            }
            4 | 5 | 7 | 17 | 20..=23 => hex(v).into(),
            6 => amount(v)?,
            8 if v.is_empty() => Value::String(String::new()),
            8 => account::address(v)?.into(),
            9 => number(v)?.into(),
            10 => i32::from_be_bytes(v.try_into()?).into(),
            11 => i64::from_be_bytes(v.try_into()?).into(),
            14 => object(f.children())?,
            15 => Value::Array(
                f.children()
                    .iter()
                    .map(|c| object(std::slice::from_ref(c)))
                    .collect::<Result<_>>()?,
            ),
            16 if name == "TransactionResult" => result_name(v[0]).ok_or("notSupported")?.into(),
            16 => v[0].into(),
            18 => paths(v)?,
            19 => Value::Array(
                v.as_chunks::<32>()
                    .0
                    .iter()
                    .map(|v| hex(v).into())
                    .collect(),
            ),
            24 | 25 => asset(v, f.tag().0 == 25)?,
            26 => currency(v)?.into(),
            _ => return Err("notSupported".into()),
        };
        require(o.get(name).is_none(), "duplicate field")?;
        o[name] = value;
    }
    Ok(o)
}
fn nft_ids(kind: &str, m: &mut Value) -> Result<()> {
    use std::collections::BTreeSet;
    let nodes = m["AffectedNodes"].as_array().ok_or("notSupported")?;
    if kind == "NFTokenMint" {
        let mut before = BTreeSet::new();
        let mut after = BTreeSet::new();
        let ids = |f: &Value| -> Result<Vec<String>> {
            f["NFTokens"]
                .as_array()
                .ok_or("notSupported")?
                .iter()
                .map(|v| {
                    Ok(v["NFToken"]["NFTokenID"]
                        .as_str()
                        .ok_or("notSupported")?
                        .to_owned())
                })
                .collect()
        };
        for n in nodes {
            let changed = &n["ModifiedNode"];
            let created = &n["CreatedNode"];
            if created["LedgerEntryType"] == "NFTokenPage" {
                after.extend(ids(&created["NewFields"])?);
            } else if changed["LedgerEntryType"] == "NFTokenPage"
                && changed["PreviousFields"].get("NFTokens").is_some()
            {
                before.extend(ids(&changed["PreviousFields"])?);
                after.extend(ids(&changed["FinalFields"])?);
            }
        }
        require(
            before.is_subset(&after) && after.len() == before.len() + 1,
            "notSupported",
        )?;
        m["nftoken_id"] = after
            .difference(&before)
            .next()
            .ok_or("notSupported")?
            .clone()
            .into();
    } else {
        let mut ids = BTreeSet::new();
        for d in nodes
            .iter()
            .map(|n| &n["DeletedNode"])
            .filter(|d| d["LedgerEntryType"] == "NFTokenOffer")
        {
            ids.insert(
                d["FinalFields"]["NFTokenID"]
                    .as_str()
                    .ok_or("notSupported")?
                    .to_owned(),
            );
        }
        if kind == "NFTokenCancelOffer" {
            m["nftoken_ids"] = json!(ids);
        } else {
            m["nftoken_id"] = ids.pop_first().ok_or("notSupported")?.into();
        }
    }
    Ok(())
}
#[test]
fn cancelled_offers_have_sorted_distinct_ids() {
    let mut m = json!({"AffectedNodes":(["B","A","B"].map(|id|json!({"DeletedNode":{"LedgerEntryType":"NFTokenOffer","FinalFields":{"NFTokenID":id}}})))});
    nft_ids("NFTokenCancelOffer", &mut m).unwrap();
    assert_eq!(m["nftoken_ids"], json!(["A", "B"]));
}
pub fn rows(pairs: &[(&[u8], &[u8])]) -> Result<Vec<Value>> {
    let mut rows = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    let mut remaining = 14usize << 20;
    for &(tx, meta) in pairs {
        let t = Object::decode(tx)?;
        let m = Object::decode(meta)?;
        let kind = t.transaction_type()?;
        let (position, status) = m.outcome()?;
        require(
            (position as usize) < pairs.len() && seen.insert(position),
            "bad transaction order",
        )?;
        let mut t = object(t.fields())?;
        let mut m = object(m.fields())?;
        require(
            t.get("NetworkID").is_none()
                || matches!(kind, "EnableAmendment" | "SetFee" | "UNLModify"),
            "wrong network",
        )?;
        if kind == "Payment" {
            t["DeliverMax"] = t["Amount"].clone();
        }
        if status == "tesSUCCESS" && matches!(kind, "Payment" | "AccountDelete" | "CheckCash") {
            m["delivered_amount"] = m
                .get("DeliveredAmount")
                .or_else(|| t.get("Amount"))
                .cloned()
                .unwrap_or("unavailable".into());
        }
        if status == "tesSUCCESS" && kind == "MPTokenIssuanceCreate" {
            m["mpt_issuance_id"] = issuance(&m)?.into();
        }
        if status == "tesSUCCESS"
            && (kind == "NFTokenCreateOffer"
                || (kind == "NFTokenMint" && t.get("Amount").is_some()))
        {
            let offer = m["AffectedNodes"]
                .as_array()
                .ok_or("notSupported")?
                .iter()
                .map(|node| &node["CreatedNode"])
                .find(|node| node["LedgerEntryType"] == "NFTokenOffer");
            if let Some(offer) = offer {
                m["offer_id"] = offer["LedgerIndex"].clone();
            } else {
                require(kind != "NFTokenCreateOffer", "notSupported")?;
            }
        }
        if status == "tesSUCCESS"
            && matches!(
                kind,
                "NFTokenCancelOffer" | "NFTokenAcceptOffer" | "NFTokenMint"
            )
        {
            nft_ids(kind, &mut m)?;
        }
        t["metaData"] = m;
        t["hash"] = TransactionId::compute(tx)?.to_string().into();
        remaining = remaining
            .checked_sub(serde_json::to_vec(&t)?.len())
            .ok_or("tooBusy")?;
        rows.push(t);
    }
    Ok(rows)
}
#[test]
fn public_projection() {
    for (raw, count, expected) in [
        (
            include_str!("../../../tests/fixtures/109037289.txt"),
            83,
            "9E868AEF3611A64455357127660131471F18D9AFB1D7F83434E7573AB7C27DE7",
        ),
        (
            include_str!("../../../tests/fixtures/109053423.txt"),
            189,
            "4AB39746F4A359B8D4BB74F9C8DD328EFBC55B04E1B37C53B5A9548E9DC00A8B",
        ),
    ] {
        let data = raw
            .lines()
            .skip(1)
            .map(|line| {
                let mut cols = line.split_whitespace();
                (
                    input::decode(cols.next().unwrap()).unwrap(),
                    input::decode(cols.next().unwrap()).unwrap(),
                )
            })
            .collect::<Vec<_>>();
        let pairs = data
            .iter()
            .map(|(t, m)| (t.as_slice(), m.as_slice()))
            .collect::<Vec<_>>();
        let all = rows(&pairs).unwrap();
        assert_eq!(all.len(), count);
        let digest = hex(&sha2::Sha256::digest(serde_json::to_vec(&all).unwrap()));
        assert_eq!(digest, expected);
    }
}

#[test]
fn permission_values_in_transactions_and_affected_nodes() {
    // Permissions with two transaction codes, a granular permission and an unknown code.
    let permissions = "F01DEF20340000001AE1EF20340000000BE1EF203400010009E1EF2034FFFFFFFFE1F1";
    let expected = json!([
        {"Permission":{"PermissionValue":"NFTokenMint"}},
        {"Permission":{"PermissionValue":"TicketCreate"}},
        {"Permission":{"PermissionValue":"PaymentMint"}},
        {"Permission":{"PermissionValue":u32::MAX}}
    ]);
    let project = |wire: &str| {
        let raw = input::decode(wire).unwrap();
        object(Object::decode(&raw).unwrap().fields()).unwrap()
    };
    let tx = project(&format!("240000001A{permissions}"));
    assert_eq!(tx["Sequence"], 26);
    assert_eq!(tx["Permissions"], expected);
    let meta = project(&format!(
        "F8E3E8{permissions}E1E1E5E6{permissions}E1E7{permissions}E1E1E4E7{permissions}E1E1F1"
    ));
    let nodes = &meta["AffectedNodes"];
    for fields in [
        &nodes[0]["CreatedNode"]["NewFields"],
        &nodes[1]["ModifiedNode"]["PreviousFields"],
        &nodes[1]["ModifiedNode"]["FinalFields"],
        &nodes[2]["DeletedNode"]["FinalFields"],
    ] {
        assert_eq!(fields["Permissions"], expected);
    }
}

#[test]
fn nft_offer_id_from_created_offer() {
    let token = "AB".repeat(32);
    let index = "CD".repeat(32);
    let page = format!("E311005056{}E8FAEC5A{token}E1F1E1E1", "EF".repeat(32));
    let offer = format!("E311003756{index}E1");
    let amount = "614000000000000001";
    let mint = "1200192400000001202A00000000";
    let create = format!("12001B24000000015A{token}");
    for (prefix, price, nodes, result, expected) in [
        (create.as_str(), amount, offer.clone(), "00", true),
        (mint, "", page.clone(), "00", false),
        (mint, amount, page.clone(), "00", false),
        (mint, amount, format!("{page}{offer}"), "00", true),
        (mint, amount, offer.clone(), "64", false),
    ] {
        let tx = input::decode(&format!(
            "{prefix}{price}68400000000000000A73008114{}",
            "11".repeat(20)
        ))
        .unwrap();
        let meta = input::decode(&format!("201C00000000F8{nodes}F10310{result}")).unwrap();
        let projected = rows(&[(&tx, &meta)]).unwrap();
        let m = &projected[0]["metaData"];
        assert_eq!(m.get("offer_id"), expected.then(|| json!(index)).as_ref());
        if prefix == mint && result == "00" {
            assert_eq!(m["nftoken_id"], token);
        }
    }
}
