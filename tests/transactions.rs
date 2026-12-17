use sha2::{Digest, Sha256};
use xrplite::{RawLedgerHeader, TransactionError, TransactionId, TransactionLeaf, TransactionRoot};

const HEADER: &[u8] = include_bytes!("fixtures/109037289.bin");
const EXTRACT: &str = include_str!("fixtures/109037289.txt");
const EXPECTED: &str = "70AFE34FBF45CAA1C383D44F0A2BD8B8B8DEC5112F0C28E0B4A637CDFFC89E0C";

fn decode(hex: &str) -> Vec<u8> {
    assert!(hex.len().is_multiple_of(2));
    (0..hex.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
        .collect()
}

fn observed() -> Vec<(Vec<u8>, Vec<u8>)> {
    let mut lines = EXTRACT.lines();
    let (body, hash) = lines.next().unwrap().split_once(' ').unwrap();
    assert_eq!(decode(body), HEADER);
    assert_eq!(
        RawLedgerHeader::try_from(HEADER)
            .unwrap()
            .hash()
            .to_string(),
        hash
    );
    let mut pairs = Vec::new();
    for line in lines {
        let mut fields = line.split(' ');
        let tx = decode(fields.next().unwrap());
        let meta = decode(fields.next().unwrap());
        let id = fields.next().unwrap();
        assert_eq!(fields.next(), None);
        assert_eq!(TransactionId::compute(&tx).unwrap().to_string(), id);
        pairs.push((tx, meta));
    }
    assert_eq!(pairs.len(), 83);
    pairs
}

fn borrow(pairs: &[(Vec<u8>, Vec<u8>)]) -> Vec<(&[u8], &[u8])> {
    pairs
        .iter()
        .map(|(t, m)| (t.as_slice(), m.as_slice()))
        .collect()
}

#[test]
fn complete_public_set_and_permutations() {
    assert_eq!(
        Sha256::digest(EXTRACT).as_slice(),
        decode("10d15d050c4786ca9c7399dada409bb276f61fc30d1988c4ec5a6098c9d2dab1")
    );
    let header = RawLedgerHeader::try_from(HEADER).unwrap();
    assert_eq!(header.transaction_root().to_string(), EXPECTED);
    let observed = observed();
    let mut pairs = borrow(&observed);
    for _ in 0..pairs.len() {
        header.check_transactions(&pairs).unwrap();
        pairs.rotate_left(1);
    }
    pairs.reverse();
    assert_eq!(
        TransactionRoot::compute(&pairs).unwrap(),
        header.transaction_root()
    );
}

#[test]
fn first_leaf_and_singleton_inner_root_are_distinct() {
    let observed = observed();
    let pairs = borrow(&observed);
    let leaf = TransactionLeaf::new(pairs[0].0, pairs[0].1).unwrap();
    assert_eq!(
        leaf.id().to_string(),
        "015F60B9FBD45CA5C7575061878B96662DE745F5DF454BE7AC4C401ACD48E630"
    );
    assert_eq!(
        leaf.hash().as_slice(),
        decode("28229A3CA3B76B568C25525A336A1616609FE096B330AF6651B716E7692C42F7")
    );
    assert_eq!(
        TransactionRoot::compute(&pairs[..1]).unwrap().to_string(),
        "7A4D13A17ADA8AC3EC7E982A18FD385C1BF98721C552E57C05A85901BB97B773"
    );
}

#[test]
fn every_omission_and_changed_metadata_fails_comparison() {
    let header = RawLedgerHeader::try_from(HEADER).unwrap();
    let mut entries = observed();
    for i in 0..entries.len() {
        let mut pairs = borrow(&entries);
        pairs.remove(i);
        let err = header.check_transactions(&pairs).unwrap_err();
        assert!(
            matches!(err, TransactionError::RootMismatch{expected,actual} if expected==header.transaction_root() && actual!=expected)
        );
        entries[i].1[0] ^= 1;
        assert!(matches!(
            header.check_transactions(&borrow(&entries)),
            Err(TransactionError::RootMismatch { .. })
        ));
        entries[i].1[0] ^= 1;
    }
    entries[0].0[0] ^= 1;
    assert_eq!(
        TransactionRoot::compute(&borrow(&entries))
            .unwrap()
            .to_string(),
        "8BC864B34AD680C8B1FF705AA8587394AB5D6A171F37DE9C793D8CE5630CC749"
    );
    assert!(header.check_transactions(&borrow(&entries)).is_err());
}

#[test]
fn duplicate_ids_fail_even_with_different_metadata() {
    let entries = observed();
    let mut pairs = borrow(&entries);
    let id = TransactionId::compute(pairs[0].0).unwrap();
    for meta in [pairs[0].1, b"different"] {
        pairs.push((pairs[0].0, meta));
        assert_eq!(
            TransactionRoot::compute(&pairs),
            Err(TransactionError::DuplicateId(id))
        );
        pairs.pop();
    }
}

#[test]
fn explicit_empty_matches_only_a_zero_commitment() {
    assert_eq!(
        TransactionRoot::compute(&[]).unwrap().to_string(),
        "00".repeat(32)
    );
    assert!(
        RawLedgerHeader::try_from(HEADER)
            .unwrap()
            .check_transactions(&[])
            .is_err()
    );
    let mut body = HEADER.to_vec();
    body[44..76].fill(0);
    let header = RawLedgerHeader::try_from(body.as_slice()).unwrap();
    header.check_transactions(&[]).unwrap();
    assert!(header.check_transactions(&[(b"a", b"b")]).is_err());
}

#[test]
fn eight_shared_nibbles_preserve_every_inner_node() {
    let a = 32976_u128.to_be_bytes();
    let b = 40328_u128.to_be_bytes();
    let pairs: [(&[u8], &[u8]); 2] = [(&a, b"a"), (&b, b"b")];
    for order in [pairs, [pairs[1], pairs[0]]] {
        assert_eq!(
            TransactionRoot::compute(&order).unwrap().to_string(),
            "C60F3E8AFF78139F37E04CE38D06B488ED617D72CCAD610F572315CEC89DD395"
        );
    }
}

#[test]
fn both_vl_prefixes_at_each_boundary() {
    for (n, hex) in [
        (
            192,
            "328352A2E4DD714FCCCEBFDFF02088417FBACD01E413E88817245930B0736298",
        ),
        (
            193,
            "8E107C71A21AD1830D9DACA59FBABDDAB6A35DFA1DF496C475A0679B10C3F4F5",
        ),
        (
            12480,
            "2D2781B24B82E6CC898897B2DB631BA9A96871982CCCFCBD00D1946881AB7ECB",
        ),
        (
            12481,
            "26867412CB384F1BB3C6BF4164D528DA90ED581AE8032C866E71CF691BE4E846",
        ),
        (
            918744,
            "41A33DDDEA4E67D7E03DC4C56CB4D5FE4EF064F5D6FFAD013020A52C56501934",
        ),
    ] {
        let leaf = TransactionLeaf::new(&vec![0xa5; n], &vec![0x5a; n]).unwrap();
        assert_eq!(leaf.hash().as_slice(), decode(hex));
    }
}

#[test]
fn reject_empty_components_and_preflight_bounds() {
    let large = vec![1; 918745];
    for bytes in [&[][..], large.as_slice()] {
        assert!(TransactionId::compute(bytes).is_err());
        assert!(matches!(
            TransactionLeaf::new(bytes, b"m"),
            Err(TransactionError::InvalidTransactionLength(_))
        ));
        assert!(matches!(
            TransactionRoot::compute(&[(b"t", bytes)]),
            Err(TransactionError::InvalidMetadataLength(_))
        ));
    }
    assert!(matches!(
        TransactionRoot::compute(&vec![(&[][..], &[][..]); 65537]),
        Err(TransactionError::TooManyTransactions(_))
    ));
    let chunk = &large[..524288];
    assert_eq!(
        TransactionRoot::compute(&[(chunk, chunk); 65]),
        Err(TransactionError::PayloadTooLarge)
    );
}

#[test]
fn generated_set_at_pair_limit() {
    let entries: Vec<_> = (0..65_536_u128)
        .map(|i| (i.to_be_bytes(), [i as u8; 17]))
        .collect();
    let pairs: Vec<_> = entries
        .iter()
        .map(|(t, m)| (t.as_slice(), m.as_slice()))
        .collect();
    assert_eq!(
        TransactionRoot::compute(&pairs).unwrap().to_string(),
        "83F1E6E04B8991ABF6F5B3A3481232782775CB5C204B54B6CE0568EE28EAF946"
    );
}

#[test]
fn combined_byte_limit_is_inclusive() {
    let meta = vec![0; 524_288];
    let txs: Vec<_> = (0..64).map(|i| vec![i; 524_288]).collect();
    let mut pairs: Vec<_> = txs
        .iter()
        .map(|tx| (tx.as_slice(), meta.as_slice()))
        .collect();
    assert_eq!(
        TransactionRoot::compute(&pairs).unwrap().to_string(),
        "2754E54BECC44C36B6A1C3A025D896C670D5DD51E86C0B5998189AD0D4657A0E"
    );
    let extra = vec![0; 524_289];
    pairs[0].1 = &extra;
    assert_eq!(
        TransactionRoot::compute(&pairs),
        Err(TransactionError::PayloadTooLarge)
    );
}
