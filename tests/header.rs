mod fixtures;

use fixtures::{PUBLIC, SYNTHETIC};
use sha2::{Digest, Sha256};
use xrplite::{HeaderLengthError, LedgerHash, RawLedgerHeader};

#[test]
fn body_checksums_match_observations() {
    let checksums = [
        "e89428e2724a2ddc1ed1c645bf4aaa26f96c44ee810ac070aa7cd5416aadca96",
        "a8cfee4611348ad31a69a09ae969f80e4f1087bf6bb4938a1c8156f20f914ff4",
    ];
    for ((body, _), checksum) in PUBLIC.into_iter().zip(checksums) {
        let digest = Sha256::digest(body);
        for (i, byte) in digest.iter().enumerate() {
            assert_eq!(format!("{byte:02x}"), checksum[2 * i..2 * i + 2]);
        }
    }
}

#[test]
fn rpc_and_openssl_vectors() {
    for (body, hex) in PUBLIC.into_iter().chain(SYNTHETIC) {
        let header = RawLedgerHeader::try_from(body.as_slice()).unwrap();
        let expected: LedgerHash = hex.to_ascii_lowercase().parse().unwrap();
        assert_eq!(header.hash().to_string(), hex);
        assert_eq!(header.hash(), expected);
        assert_eq!(header.check_hash(expected), Ok(()));
    }
}

#[test]
fn every_bit_matters_including_flags() {
    for (body, hex) in PUBLIC {
        let expected = hex.parse().unwrap();
        for offset in 0..body.len() {
            for bit in 0..8 {
                let mut changed = *body;
                changed[offset] ^= 1 << bit;
                let header = RawLedgerHeader::try_from(changed.as_slice()).unwrap();
                let mismatch = header.check_hash(expected).unwrap_err();
                assert_eq!(mismatch.expected, expected);
                assert_eq!(mismatch.actual, header.hash());
                assert_ne!(mismatch.actual, expected, "offset {offset} bit {bit}");
            }
        }
    }
}

#[test]
fn only_exact_length_is_hashable() {
    let input = [0; 1024];
    for len in (0..118).chain(119..=input.len()) {
        assert_eq!(
            RawLedgerHeader::try_from(&input[..len]).unwrap_err(),
            HeaderLengthError { actual: len }
        );
    }
}

#[test]
fn hex_is_strict_even_at_exact_byte_length() {
    let hex = PUBLIC[0].1;
    for invalid in [
        String::new(),
        hex[1..].into(),
        format!("{hex}0"),
        format!("0x{hex}"),
        format!(" {hex}"),
        format!("{hex}\n"),
        format!("+{}", &hex[1..]),
        format!("{}g", &hex[1..]),
        format!("é{}", &hex[2..]),
    ] {
        assert!(invalid.parse::<LedgerHash>().is_err(), "{invalid:?}");
    }
    let mixed = "aB01".repeat(16);
    assert_eq!(
        mixed.parse::<LedgerHash>().unwrap().to_string(),
        mixed.to_ascii_uppercase()
    );
}
