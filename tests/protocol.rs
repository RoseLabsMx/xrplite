use xrplite::protocol::Object;
fn bytes(s: &str) -> Vec<u8> {
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
        .collect()
}
#[test]
fn public_transaction_and_metadata_roundtrip() {
    let mut count = 0;
    for line in include_str!("fixtures/109037289.txt").lines().skip(1) {
        for s in line.split_whitespace().take(2) {
            let raw = bytes(s);
            let obj = Object::decode(&raw).unwrap();
            assert_eq!(obj.encode().unwrap(), raw);
            count += 1;
        }
    }
    assert_eq!(count, 166);
}
#[test]
fn invalid_framing() {
    for s in [
        "E1",
        "F1",
        "120000120007",
        "2400000001120000",
        "02010000",
        "F9120000F1",
        "F9EA",
        "F9EAF1",
        "73FF",
        "8101AB",
        "011301FF",
        "00FFFF",
    ] {
        assert!(Object::decode(&bytes(s)).is_err(), "{s}");
    }
}

#[test]
fn public_formats_and_positions() {
    use xrplite::protocol::*;
    let mut indices = std::collections::BTreeSet::new();
    for line in include_str!("fixtures/109037289.txt").lines().skip(1) {
        let mut cols = line.split_whitespace();
        let raw = bytes(cols.next().unwrap());
        let tx = Object::decode(&raw).unwrap();
        tx.transaction_type().unwrap();
        let meta = bytes(cols.next().unwrap());
        let (index, _) = Object::decode(&meta).unwrap().outcome().unwrap();
        assert!(indices.insert(index));
    }
    assert!(indices.into_iter().eq(0..83));
    assert_eq!(transaction_name(102), Some("UNLModify"));
    assert_eq!(entry_name(0x61), Some("AccountRoot"));
    assert_eq!(result_name(124), Some("tecNO_DST"));
    assert!(
        Object::decode(&bytes("120000"))
            .unwrap()
            .transaction_type()
            .is_err()
    );
}
#[test]
fn amendment_boundary() {
    use xrplite::protocol::*;
    let mut raw = bytes("1100662200000000");
    assert!(Rules::from_entry(&raw).unwrap().check_gate(35).is_err());
    // First half of OpenSSL SHA-512 over the three ASCII bytes AMM.
    raw.extend(bytes(
        "0313208CC0774A3BF66D1D22E76BBDA8E8A232E6B6313834301B3B23E8601196AE6455",
    ));
    let old = Rules::from_entry(&raw[..8]).unwrap();
    let new = Rules::from_entry(&raw).unwrap();
    new.check_gate(35).unwrap();
    assert!(new.retains(&old) && new.retains(&new));
    assert!(!old.retains(&new));
    *raw.last_mut().unwrap() ^= 1;
    assert!(Rules::from_entry(&raw).is_err());
}

#[test]
fn public_test_network_locators() {
    use xrplite::protocol::Ctid;
    for (text, n, i, net) in [
        ("C00895AA00040001", 562602, 4, 1),
        ("C008E90300110002", 583939, 17, 2),
    ] {
        let c = Ctid::parse(text).unwrap();
        assert_eq!((c.sequence, c.index, c.network), (n, i, net));
        assert_eq!(c.encode().unwrap(), text);
    }
    assert!(Ctid::parse("C00895AA000400010").is_err());
    assert!(Ctid::parse("D00895AA00040001").is_err());
}
