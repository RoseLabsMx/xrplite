# Offline history bundle experiment

M26.10 uses an experimental local transport format. No network service, runtime download, trust import or publication is enabled. Use only authorized exports. The source must independently supply complete transaction and metadata bytes. Never generate bundles by sending bulk requests to public peers.

Run `python3 -B tools/history_bundle.py OUTPUT NEWEST.json ... OLDEST.json` with one successful binary ledger result per file. Each must contain the ledger header in `ledger_data` and expanded binary transaction rows with `hash`, `tx_blob` and `meta_blob`. The packer checks the header hash, transaction IDs, full transaction tree and consecutive parent links using the independent Python implementation. It accepts up to 16 MiB per input file and requires a new output path. Larger inputs need separate format review.

## XLHB version 1

All integers are unsigned 32-bit big-endian. The envelope starts with four bytes `XLHB`, version 1, network ID 0, highest sequence and frame count (1–32). Frames descend by one ledger each. A frame contains payload length, the 32-byte SHA-256 digest of the payload and the payload. The payload is an unprefixed 118-byte ledger header followed by the [binary body](../src/body.rs), a pair count and exactly that many pairs of length-prefixed transaction and metadata bytes. An empty ledger has an explicit zero count. Multi-frame files are limited to 8 MiB. Single-frame payloads are limited to a header plus the maximum body. No compression, padding, manifests, trust history or local store offsets are accepted.

Checksums detect accidental corruption. Network ID is a declaration by the exporter. A bundle alone cannot establish network identity, completeness beyond its own range or trust. Reconstruct every link from the exact child and verify every transaction and metadata set. Any future importer must independently repeat all ordinary historical admission and durability checks against the current guarded target.

The [pinned public fixture](../tests/fixtures/README.md) for 109037289 supplies the first vector. Reconstruct its binary JSON projection from the header, digest and transaction rows as in [the test](../tools/test_history_bundle.py). Its one-frame file is 90,927 bytes with SHA-256 `fea5140414ca9426e43ed6dab904a195d22e8b4b7d192a4542ec5b20e60d4f12`. No captured operational data is required.

Check the entire file offline with `target/release/xrplite check-bundle CHILD_HEADER OUTPUT`. Supply the next ledger's unprefixed 118-byte binary header independently. The Rust checker verifies checksums before decoding each payload and rechecks sequence, hash, parent close time, increasing close time and canonical transaction roots in descending order. It rejects the entire comparison on the first error, including trailing input. A success reports only an unanchored match. No database is opened. The child file cannot grant authority.
