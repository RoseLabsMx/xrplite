use serde_json::{Value, json};
use xrplite::{
    RawLedgerHeader,
    evidence::{Error, History, Manifest, PublicKey, SignedList, Validation, Votes},
};

fn fixtures() -> Value {
    serde_json::from_str(include_str!("fixtures/signatures.json")).unwrap()
}
fn bytes(x: &Value) -> Vec<u8> {
    let s = x.as_str().unwrap();
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
fn key(name: &str) -> PublicKey {
    fixtures()[name].as_str().unwrap().parse().unwrap()
}
fn event(name: &str) -> Manifest {
    Manifest::verify(&bytes(&fixtures()[name])).unwrap()
}
fn vote(name: &str) -> Validation {
    Validation::verify(&bytes(&fixtures()["votes"][name])).unwrap()
}
fn verify(x: &Value, pin: &str) -> Result<Vec<SignedList>, Error> {
    SignedList::verify(&serde_json::to_vec(x).unwrap(), key(pin))
}
fn list(name: &str) -> SignedList {
    verify(&fixtures()[name], if name == "second" { "p2" } else { "p" })
        .unwrap()
        .remove(0)
}
fn history() -> History {
    let mut h = History::new(&[key("p"), key("p2")], 800, 1500).unwrap();
    h.apply(&list("list"), 900).unwrap();
    h
}

#[test]
fn frozen_validation_and_tampering() {
    let raw = include_bytes!("fixtures/109037289.val");
    let v = Validation::verify(raw).unwrap();
    let header = RawLedgerHeader::try_from(&include_bytes!("fixtures/109037289.bin")[..]).unwrap();
    assert_eq!(v.ledger_hash(), header.hash());
    assert_eq!(v.sequence(), 109037289);
    assert_eq!(v.signing_time(), 850777215);
    assert!(v.is_full());
    assert_eq!(
        v.signer().to_string(),
        "02724B8D603A2614AA36E7362477D8E644AD4DD07BF0C93B9513127A09006423AC"
    );
    for i in 0..raw.len() {
        assert!(Validation::verify(&raw[..i]).is_err());
        let mut changed = *raw;
        changed[i] ^= 1;
        assert!(Validation::verify(&changed).is_err(), "{i}");
    }
    for data in [
        [&raw[..57], &raw[91..]].concat(),
        [&raw[5..10], &raw[..5], &raw[10..]].concat(),
        [&raw[..5], raw].concat(),
        [&raw[..], &[0xe1]].concat(),
    ] {
        assert!(Validation::verify(&data).is_err());
    }
}

#[test]
fn full_template_der_and_clock_edges() {
    for name in ["legacy", "drops", "amendments", "high"] {
        assert!(vote(name).is_full());
    }
    let x = fixtures();
    for name in [
        "flagged_high",
        "missing",
        "zero_cookie",
        "unknown_flags",
        "unknown_field",
    ] {
        assert!(
            Validation::verify(&bytes(&x["votes"][name])).is_err(),
            "{name}"
        );
    }
    let mut amended = bytes(&x["votes"]["amendments"]);
    *amended.last_mut().unwrap() ^= 1;
    assert_eq!(Validation::verify(&amended).unwrap_err(), Error::Signature);
    let v = vote("full");
    assert!(v.current(1179, 1000) && v.current(701, 0));
    assert!(!v.current(1180, 0) && !v.current(700, 0));
    assert!(v.current(1000, 1179) && !v.current(1000, 1180));
    assert!(!v.current(u32::MAX, 0));
    assert!(!vote("partial").is_full());
    assert_eq!(
        Validation::verify(&vec![0; 16385]).unwrap_err(),
        Error::Limit
    );
}

#[test]
fn delegation_requires_both_signatures_and_terminal_shape() {
    let a = event("manifest");
    assert_eq!(a.master(), key("m"));
    assert_eq!(a.signer(), Some(key("s")));
    assert_eq!(a.sequence(), 1);
    assert!(event("revoke").signer().is_none());
    let x = fixtures();
    assert!(Manifest::verify(&bytes(&x["bad_domain"])).is_err());
    let data = bytes(&x["manifest"]);
    for i in 0..data.len() {
        assert!(Manifest::verify(&data[..i]).is_err());
        let mut bad = data.clone();
        bad[i] ^= 1;
        assert!(Manifest::verify(&bad).is_err(), "{i}");
    }
    let mut bad = data;
    bad[1..5].fill(255);
    assert!(Manifest::verify(&bad).is_err());
    assert_eq!(Manifest::verify(&[0; 359]).unwrap_err(), Error::Limit);
    for prefix in ["ED", "02", "04"] {
        assert!(
            format!("{prefix}{}", "00".repeat(32))
                .parse::<PublicKey>()
                .is_err()
        );
    }
}

#[test]
fn exact_signed_blob_and_strict_schema() {
    let x = fixtures();
    let r = list("list");
    assert_eq!(r.sequence(), 1);
    assert_eq!(r.publisher(), key("p"));
    assert_eq!((r.effective(), r.expiration(), r.len()), (900, 1300, 1));
    assert_eq!(verify(&x["list"], "p2").unwrap_err(), Error::Untrusted);
    for name in [
        "mismatch",
        "duplicate",
        "duplicate_field",
        "collision",
        "bad_interval",
    ] {
        assert!(verify(&x[name], "p").is_err(), "{name}");
    }
    for (field, value) in [
        ("version", json!(3)),
        ("manifest", json!("!")),
        ("blobs_v2", json!([])),
        ("blobs_v2", Value::Null),
        ("signature", json!("00")),
        ("public_key", x["m"].clone()),
        ("extra", json!(true)),
    ] {
        let mut bad = x["list"].clone();
        bad[field] = value;
        assert!(verify(&bad, "p").is_err(), "{field}");
    }
    let mut bad = x["list"].clone();
    bad["blob"] = x["fork"]["blob"].clone();
    assert_eq!(verify(&bad, "p").unwrap_err(), Error::Signature);
    let mut collection = x["collection"].clone();
    collection["blobs_v2"] = json!(vec![collection["blobs_v2"][0].clone(); 6]);
    assert!(verify(&collection, "p").is_err());
    assert_eq!(
        SignedList::verify(&vec![0; 1048577], key("p")).unwrap_err(),
        Error::Limit
    );
}

#[test]
fn timed_collection_rotation_and_removal() {
    let c = verify(&fixtures()["collection"], "p").unwrap();
    assert_eq!(c.len(), 2);
    let mut h = history();
    assert_eq!(h.apply(&c[1], 1099), Err(Error::Future));
    let mut votes = Votes::new(42).unwrap();
    assert_eq!(votes.record(&h, &vote("full"), 1000, 1000), Ok(key("m")));
    h.apply(&c[1], 1100).unwrap();
    assert_eq!(h.apply(&c[0], 1100), Err(Error::Stale));
    assert!(h.resolve(&vote("full"), 1100, 1100).is_err());
    assert!(h.resolve(&vote("early"), 1100, 1100).is_err());
    assert_eq!(h.resolve(&vote("next"), 1100, 1100), Ok(key("m")));
    assert_eq!(
        votes.record(&h, &vote("next"), 1100, 1100),
        Err(Error::Duplicate)
    );
    assert_eq!(
        votes.record(&h, &vote("fork"), 1100, 1100),
        Err(Error::Conflict)
    );
    assert_eq!(
        votes.record(&h, &vote("next"), 1100, 1100),
        Err(Error::Conflict)
    );
    let mut h = history();
    h.apply(&list("delist"), 1000).unwrap();
    assert!(h.resolve(&vote("full"), 1000, 1000).is_err());
}

#[test]
fn explicit_history_revocations_and_no_stale_fallback() {
    let mut h = history();
    assert_eq!(h.apply(&list("future"), 1199), Err(Error::Future));
    assert_eq!(h.apply(&list("list"), 1300), Err(Error::Expired));
    assert!(h.resolve(&vote("full"), 1300, 1000).is_err());
    assert!(h.resolve(&vote("partial"), 1000, 1000).is_err());
    h.apply_manifest(&event("rotate"), 1100).unwrap();
    assert!(h.resolve(&vote("full"), 1000, 1000).is_err());
    assert!(h.resolve(&vote("full"), 1100, 1100).is_err());
    assert_eq!(h.resolve(&vote("next"), 1100, 1100), Ok(key("m")));
    assert_eq!(
        h.apply_manifest(&event("manifest"), 1101),
        Err(Error::Stale)
    );
    h.apply_manifest(&event("revoke"), 1101).unwrap();
    assert!(h.resolve(&vote("next"), 1102, 1101).is_err());
    assert_eq!(
        h.apply_manifest(&event("rotate"), 1102),
        Err(Error::Revoked)
    );
    assert!(h.apply(&list("rotated"), 1102).is_err());
    let mut h = history();
    h.apply_manifest(&event("revoke_p"), 1000).unwrap();
    assert!(h.resolve(&vote("full"), 1000, 1000).is_err());
    assert_eq!(h.apply(&list("newkey"), 1100), Err(Error::Revoked));
    let mut h = history();
    h.apply(&list("newkey"), 1000).unwrap();
    assert_eq!(h.apply(&list("oldkey"), 1100), Err(Error::Stale));
}

#[test]
fn single_master_across_publishers_and_conflict_quarantine() {
    let mut h = history();
    h.apply(&list("second"), 900).unwrap();
    let mut votes = Votes::new(42).unwrap();
    assert_eq!(votes.record(&h, &vote("full"), 1000, 1000), Ok(key("m")));
    assert_eq!(
        votes.record(&h, &vote("full"), 1000, 1000),
        Err(Error::Duplicate)
    );
    assert!(
        Votes::new(43)
            .unwrap()
            .record(&h, &vote("full"), 1000, 1000)
            .is_err()
    );
    assert_eq!(h.apply(&list("fork"), 1000), Err(Error::Conflict));
    assert!(h.resolve(&vote("full"), 1000, 1000).is_err());
    let mut h = history();
    assert_eq!(h.apply_manifest(&event("same"), 1000), Err(Error::Conflict));
    assert!(h.resolve(&vote("full"), 1000, 1000).is_err());
}

#[test]
fn no_backdating_and_revocation_before_listing() {
    let mut h = History::new(&[key("p")], 900, 1001).unwrap();
    h.apply_manifest(&event("revoke"), 900).unwrap();
    assert_eq!(h.apply(&list("list"), 999), Err(Error::Revoked));
    assert!(h.resolve(&vote("full"), 1000, 1000).is_err());
    let mut h = History::new(&[key("p")], 900, 1001).unwrap();
    h.apply(&list("list"), 1000).unwrap();
    assert_eq!(h.resolve(&vote("full"), 1000, 1000), Ok(key("m")));
    for (now, seen) in [
        (1000, 0),
        (999, 999),
        (1000, 999),
        (1001, 1000),
        (1000, 1001),
    ] {
        assert!(h.resolve(&vote("full"), now, seen).is_err());
    }
    assert!(History::new(&[key("p"); 9], 1, 2).is_err());
    assert!(History::new(&[key("p"); 2], 1, 2).is_err());
    assert!(History::new(&[], 1, 2).is_err());
    assert!(History::new(&[key("p")], 2, 2).is_err());
}

#[test]
fn list_expiration_and_publisher_rotation_block_old_authority() {
    let mut h = history();
    h.apply_manifest(&event("publisher_next"), 1000).unwrap();
    assert!(h.resolve(&vote("full"), 1000, 1000).is_err());
    h.apply(&list("newkey"), 1000).unwrap();
    assert_eq!(h.resolve(&vote("full"), 1000, 1000), Ok(key("m")));
    assert!(h.apply(&list("list"), 1000).is_err());
    assert_eq!(h.apply(&list("future"), 1300), Err(Error::Expired));
    let mut h = history();
    h.apply(&list("rotated"), 1100).unwrap();
    h.apply_manifest(&event("revoke"), 1100).unwrap();
    assert_eq!(h.apply(&list("second"), 1100), Err(Error::Revoked));
    assert_eq!(h.resolve(&vote("next"), 1100, 1100), Err(Error::Revoked));
}

#[test]
fn cli_bounded_signature_comparisons() {
    use std::process::Command;
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_xrplite"))
            .args(args)
            .output()
            .unwrap()
    };
    let sample = "tests/fixtures/109037289.val";
    let v = run(&["validation", sample]);
    assert!(
        v.status.success()
            && String::from_utf8(v.stdout)
                .unwrap()
                .contains("signature-only sequence=109037289")
    );
    let dir = std::path::Path::new(env!("CARGO_TARGET_TMPDIR"));
    let m = dir.join("sample.man");
    let l = dir.join("list.json");
    std::fs::write(&m, bytes(&fixtures()["revoke"])).unwrap();
    std::fs::write(&l, serde_json::to_vec(&fixtures()["collection"]).unwrap()).unwrap();
    let m = m.to_str().unwrap();
    let l = l.to_str().unwrap();
    let rev = run(&["manifest", m]);
    assert!(
        rev.status.success()
            && String::from_utf8(rev.stdout)
                .unwrap()
                .contains("revoked=true")
    );
    let pin = key("p").to_string();
    let ok = run(&["validator-list", l, &pin, "1100"]);
    assert!(ok.status.success() && String::from_utf8(ok.stdout).unwrap().contains("sequence=2"));
    for (args, code) in [
        (vec!["validation", m], 1),
        (vec!["manifest", sample], 1),
        (vec!["validator-list", l, &pin, "899"], 1),
        (vec!["validator-list", l, &pin, "1400"], 1),
        (vec!["validator-list", l, &pin], 2),
        (vec!["validation", "missing"], 3),
        (vec!["manifest", m, "extra"], 2),
        (vec!["validator-list", l, "private-value", "1000"], 2),
    ] {
        let result = run(&args);
        assert_eq!(result.status.code(), Some(code));
        assert!(
            result.stdout.is_empty()
                && !String::from_utf8(result.stderr)
                    .unwrap()
                    .contains("private-value")
        );
    }
}

#[test]
fn alternate_signed_hashes_do_not_match_the_observed_closes() {
    let lines = include_str!("fixtures/live-alternates.hex")
        .lines()
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 2);
    for (line, digest) in lines.into_iter().zip([
        "C9A28331A18B25B9865BE3D670E4C8DC4786E5E9F3674E7F949EC3CAD62BD79E",
        "F70F7E536E37035BABDAA5EF3C53D8C78BE3E1AE2379B60D1583AF0B514820DB",
    ]) {
        let fields = line.split_ascii_whitespace().collect::<Vec<_>>();
        let v = Validation::verify(&bytes(&json!(fields[2]))).unwrap();
        assert!(v.is_full());
        assert_eq!(v.sequence(), fields[0].parse::<u32>().unwrap());
        assert_eq!(v.ledger_hash().to_string(), digest);
        assert_ne!(v.ledger_hash(), fields[1].parse().unwrap());
    }
}
