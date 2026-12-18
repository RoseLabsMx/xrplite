# Third-party material

The [MIT license](LICENSE) covers original XRPLite work. Third-party material retains its own terms.

## Included material

* [XRPLF/xrpld 3.5.0](https://github.com/XRPLF/xrpld/tree/fc46e966d221aea0b78d9d3088c5c0be4151b79f) is the source for the [protocol catalog](src/protocol/catalog.rs). Preserve its [ISC notice](docs/xrpld-LICENSE.md). The [input checksums](tools/protocol.sha256) include the license. See [testing](docs/testing.md) for regeneration and independent comparisons.
* The optional XRPLA reader uses zstd, zstd-safe and zstd-sys. Preserve their [BSD notices](docs/zstd-LICENSE.txt). See [archive provenance](docs/verification.md#archive-references).
* The journal uses `lz4_flex`. Its [MIT notice](docs/lz4-flex-LICENSE.txt) accompanies the source and local container build.
* [Fixture provenance](tests/fixtures/README.md) identifies public ledger observations and synthetic controls. No separate license was identified for those public ledger facts.

## Dependencies and redistribution

Cargo resolves dependencies from [Cargo.lock](Cargo.lock). To list the declared terms for all targets, run the following from the repository root.

```sh
cargo metadata --locked --format-version 1 | python3 -c '
import json, sys
for p in sorted(json.load(sys.stdin)["packages"], key=lambda p: (p["name"], p["version"])):
    if p["source"]:
        print(p["name"], p["version"], p["license"] or p["license_file"])'
```

An `OR` expression allows a choice. An `AND` expression requires all listed terms. In particular, review the combined terms for AWS-LC, ring and Unicode data, the C library bundled with secp256k1-sys and the [CDLA terms](https://cdla.dev/permissive-2-0/) for the webpki-roots data. Python tools use [websockets](https://github.com/python-websockets/websockets) under BSD-3-Clause.

Before redistributing binaries or images, inventory the actual linked and bundled components, including native OpenSSL, the Rust runtime and OS packages. Collect their license texts, attribution and any required notices for that build. Cargo metadata and the notices here alone do not cover a binary distribution.
