// Untrusted RPC observations. See README.md for provenance and independent checks.
pub const PUBLIC: [(&[u8; 118], &str); 2] = [
    (
        include_bytes!("109037288.bin"),
        "BF4677D62FA6D27A4E7F89C9E3ACC159DC929A6213EEA095482584AEF8A20A2D",
    ),
    (
        include_bytes!("109037289.bin"),
        "4696C29D97A415468856197E4CFB3FF5B5CD8BBEB1C51F4D7BCD4C9906B87FD9",
    ),
];

// Arbitrary bytes with OpenSSL expectations.
pub const SYNTHETIC: [(&[u8; 118], &str); 2] = [
    (
        &[0; 118],
        "ABD97682A11460A2E538C1C6547BABBF8DCCF4904BF3F10DAA662EF163FFCF25",
    ),
    (
        &[0x80; 118],
        "6845B200DF1E8D4B57F8FC43AA6D3751B75BBDC776CF61223E85ACB5F7B65794",
    ),
];
