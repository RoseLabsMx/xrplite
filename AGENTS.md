# Working on XRPLite

Read [the overview](README.md), [architecture](docs/architecture.md), [trust model](docs/trust-model.md) and [verification rules](docs/verification.md) before changing behavior.

## Scope

Maintain one Rust package, one autonomous Mainnet lifecycle and a read-only RPC service. No validator participation, transaction execution, submission, wallet management or broadcasting. Keep consumers independent of storage and protocol decisions. Never contact private infrastructure, deploy or push without explicit authorization. Keep identities, addresses of private systems and raw captures out of source, logs and images.

## Invariants

* A peer, RPC result, matching hash or transaction root cannot authorize a ledger. Check current signed membership, rotations, revocations, one vote per master, conflicts, clock bounds, quorum, authenticated parent proofs and amendments. Preserve quarantine and conflict evidence. Do not lower trust thresholds on failure.
* Require complete canonical transaction sets and continuous guarded coverage. Preserve the distinction between directly supported tips and hash-linked history. Missing data cannot prove absence. Reject ambiguous or unsupported requests.
* Keep exclusive ownership of the journal and guard. Verify replay bytes before decoding. Preserve trust history when pruning bodies. Test interruption at every persistence boundary.
* Keep acquisition public, rate limited and bounded. Maintain one live writer, a single sequential alternate after a qualifying timeout, and priority over optional history. Keep joins and repairs available.
* Prefer safe Rust, explicit errors, checked arithmetic and bounded allocations. Never panic on external input. Keep memory below 6 GiB and target one to two CPU cores. Measure reads and writes independently at equivalent durability before optimizing.

## Review

Pin primary sources, transformations, licenses and hashes for protocol changes. Use independent expectations and preserve discrepancies as regression cases. Keep tests, API examples, configuration and deployment files consistent. Run the [offline checks](docs/testing.md) and relevant interruption, differential and opt-in network checks. Report skipped checks and limitations. Do not claim production readiness from short trials.
