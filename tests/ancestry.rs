use xrplite::{RawLedgerHeader, ingest::compare_body};
#[test]
fn descending_requires_each_exact_link_and_body() {
    let chain: Vec<_> = include_str!("fixtures/chain.jsonl")
        .lines()
        .zip(101..)
        .map(|(line, i)| compare_body(line.as_bytes(), i).unwrap())
        .collect();
    let a = &chain[0].header;
    let b = &chain[1].header;
    let c = &chain[2].header;
    c.check_hash(
        "68DA32B9CD307A3CF34C1195ABC143D5B485867E1B30AB50285149BEEFE78CD9"
            .parse()
            .unwrap(),
    )
    .unwrap();
    let (tx, meta) = &chain[1].rows[0];
    let set: &[(&[u8], &[u8])] = &[(tx, meta)];
    assert!(c.check_parent_body(a, &[]).is_err());
    assert!(c.check_parent_body(b, &[]).is_err());
    assert!(c.check_parent_body(b, &[(tx, b"x")]).is_err());
    for offset in [0, 12, 108] {
        let mut fork = *c.wire_bytes();
        fork[offset] ^= 1;
        assert!(
            RawLedgerHeader::try_from(fork.as_slice())
                .unwrap()
                .check_parent_body(b, set)
                .is_err()
        );
    }
    c.check_parent_body(b, set).unwrap();
    b.check_parent_body(a, &[]).unwrap();
}
