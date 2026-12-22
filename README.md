# XRPLite

XRPLite is a lightweight, non-validating XRP Ledger node written in Rust. It follows Mainnet over the peer network, verifies signed validator support and ledger contents, and serves retained history over HTTP and WebSocket APIs.

**Experimental.** Suitable for evaluation. Independent security review and sustained Mainnet qualification remain open.

## What it verifies

XRPLite checks validator lists, manifests and votes against its configured trust roots. It verifies header links, selected parent state proofs and the complete transaction and metadata commitment before publishing a ledger. It can fetch older ledgers by following authenticated parent hashes.

It relies on validator agreement for transaction execution. It does not execute transactions, replicate full account state, sign, submit, vote or relay. Read the [trust model](docs/trust-model.md) before relying on the results.

## Quick start

Use Linux or macOS with Rust, a C toolchain, CMake, pkg-config and OpenSSL. See [installation](docs/installation.md) for setup and deployment.

**Network access** — The local sample binds HTTP RPC and metrics to `127.0.0.1:5005` and WebSocket to `127.0.0.1:6006`. The server sample accepts IPv4 connections on all interfaces. [Compose](docs/installation.md#docker-and-compose) publishes ports 5105 and 6106 on host loopback. Neither service authenticates clients or provides TLS. The default [xrpld release check](docs/amendments.md) contacts public GitHub every six hours. To opt out, set `xrpld_version_check=false` under `[node]`.

```sh
cargo build --locked --release
work=$(mktemp -d)
cp deploy/local.cfg "$work/xrplite.cfg"
target/release/xrplite check --config "$work/xrplite.cfg"
target/release/xrplite run --config "$work/xrplite.cfg"
```

The node creates its own identity and database next to the copied configuration. It connects to public peers and validator list sites, then begins accumulating history. Keep the directory for restarts. New stores use Zstandard. See [storage migration and rollback](docs/storage.md#upgrading-and-rolling-back) before upgrading an existing store or returning to an older binary. Use a persistent location for longer runs and [plan disk capacity](docs/storage.md) before starting.

From another terminal, inspect local progress.

```sh
curl -sS http://127.0.0.1:5005/ -H 'Content-Type: application/json' \
  --data '{"method":"server_info","params":[{}]}'
```

Look for `validated_ledger` and `complete_ledgers`. When tracking, request a first validated read.

```sh
curl -fsS http://127.0.0.1:5005/ -H 'Content-Type: application/json' \
  --data '{"method":"ledger","params":[{"ledger_index":"validated","api_version":2}]}'
```

Check `result.status` and `result.validated`. The node can serve older retained ledgers while it waits for a fresh tip. Stop with Ctrl-C.

## Documentation

| Operators | Developers |
|---|---|
| [Installation and deployment](docs/installation.md) | [Architecture](docs/architecture.md) |
| [Configuration](docs/configuration.md) | [Verification](docs/verification.md) |
| [HTTP and WebSocket API](docs/rpc-api.md) | [Trust model](docs/trust-model.md) |
| [Logging and recovery](docs/operations.md) | [Testing](docs/testing.md) |
| [Health and alerts](docs/operations.md#probes-and-alerts) | [Release evidence](docs/release.md) |
| [Backup and restore](docs/storage.md#verified-backup-and-restore) | [Amendment response](docs/amendments.md) |
| [Storage](docs/storage.md) | [Roadmap](docs/roadmap.md) |

See [contributing](CONTRIBUTING.md) and [security reporting](SECURITY.md). Original work is distributed under [MIT](LICENSE). [Third-party notices](THIRD_PARTY.md) cover derived data and dependencies.
