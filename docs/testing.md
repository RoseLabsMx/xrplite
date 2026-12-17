# Testing

Run from the repository root with the pinned Rust toolchain. Install Python 3.12 or newer and OpenSSL 3 or newer. Fetching dependencies requires network access. The following tests then run offline with local loopback sockets.

```sh
cargo fetch --locked
python3 -m venv .venv
. .venv/bin/activate
python -m pip install -r tools/requirements.txt
cargo fmt --check
cargo clippy --offline --locked --all-targets -- -D warnings
cargo test --offline --locked --release
python -B -m unittest discover -s tools
python -B tools/check_signatures.py
(cd tests/fixtures && shasum -a 256 -c SHA256SUMS)
```

The Rust suite includes malformed wire data, conflict and revocation handling, public transaction sets, RPC examples, interrupted publication, journal packing and corrupt body repair. Run the larger index test separately with `cargo test --release --locked retention_index_window -- --ignored`. See [fixture provenance](../tests/fixtures/README.md).

## Independent references

Use a clean copy of [xrpld 3.5.0](https://github.com/XRPLF/xrpld/tree/fc46e966d221aea0b78d9d3088c5c0be4151b79f) and set `XRPLD_SRC` to its root. The generator checks the inputs in `tools/protocol.sha256`. The quorum comparison compiles a bounded C++20 reference harness outside the node.

```sh
tmp=$(mktemp -d)
python3 -B tools/protocol.py "$XRPLD_SRC" > "$tmp/catalog.rs"
rustfmt --edition 2024 "$tmp/catalog.rs"
cmp src/protocol/catalog.rs "$tmp/catalog.rs"
python3 -B tools/check_quorum.py "$XRPLD_SRC"
python3 -B tools/audit_manifest.py > "$tmp/manifest.json"
python3 -B tools/audit_manifest.py --verify "$tmp/manifest.json"
```

For an independent audit compare a second checkout against a separately supplied manifest. The manifest covers committed files only.

## Live checks

These commands are optional and contact public Mainnet services. Run one at a time. The restart test uses a disposable database and a random loopback port. The other probes expect an existing local Mainnet node with metrics enabled. Never use production data for interruption tests.

```sh
cargo build --release --locked
python -B tools/observer_soak.py --online --restart --compact --compare --seconds 180
python -B tools/check_node.py --online --port 5005 --samples 1
umask 077
trial=$(mktemp -d)
python -B tools/tip_probe.py --online --seconds 180 > "$trial/tip.jsonl"
python -B tools/tip_report.py "$trial/tip.jsonl"
```

The tip probe pairs one-second loopback polls with public ledger notifications. Reported age uses local UTC minus the complete ledger's close time. A negative value signals a future timestamp. Positive sequence lag means the local node trails the last notification. Notifications older than 12 seconds are excluded. An optional `--rpc-samples FILE` accepts sanitized JSON lines with receipt time `utc`, validated index `seq` and uppercase `hash` from an authorized reference. The report pairs observations within 750 ms and rejects conflicting hashes.

For longer evaluations, `monitor_node.py` samples local readiness and `qualification_report.py` checks continuity of monitoring and comparison logs. Review gaps, unavailable reads, hash agreement, CPU, resident memory, disk growth and overlay traffic before drawing conclusions. A short trial does not qualify a release.
