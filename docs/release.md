# Release evidence and support

**Decision on 2026-12-22** · Hold RC1. The working tree on `e38a6e1` remains experimental at `0.1.0`. No release tag, distribution, deployment or production recommendation. The [implementation plan](v1-implementation-plan.md#release-decisions) defines the qualification gates. Replace preliminary evidence with results from a frozen revision for each candidate.

## Evidence register

| Area | Status and scope | Remaining work |
|---|---|---|
| M28 monitoring | Short check passed on macOS arm64. Two ready observations in 35 seconds. The strict 30-day verdict is incomplete. The maximum scrape test reserves 2 KiB for periodic metrics. Thirteen Prometheus rules validated with promtool 3.17.0. | Run 30 consecutive days on a fixed build. Rehearse alert routing and check the dashboard against the actual environment. |
| M28.5 protocol | The one-shot public check returned stable 3.5.0. Offline tests cover malformed and unstable tags, outage, recovery and unsupported majority versus activation. | Assign people to the [response timetable](amendments.md) and rehearse the next actual protocol change against independent fixtures. |
| M29 recovery | A 180-second disposable public Mainnet trial used five peer slots, standard timing, optional history and the previous raw reader `a17a028`. After a forced process exit and compaction, 100 bodies migrated. The node advanced with v1 writes, stopped in 0.92 s and rolled back 189 bodies. The previous reader verified the raw store. Backup took 173 ms and restore 181 ms through ledger 109165237. The first attempt rejected a symlinked temporary path. The repeat used a canonical path. A separate 90-second new-store run verified a v1 backup and restore of 107 bodies through 109165409 in 136 ms and 108 ms respectively. | This is warm process recovery. Exercise cold full-volume recovery, both retention floors, repeated retirement, actual power loss, device errors, slow storage and throttling. |
| M30 clients | Two concurrent local clients completed 60 scheduled reads over 30 seconds with zero request failures. P95 in ms was 36.62 for 11 ledger reads, 30.09 for 20 tx reads and 31.09 for 10 transaction_entry reads. A second 60-request run on the new v1 store had zero errors and advanced by seven live and 23 optional history commits. | Independent 3.5.0 campaign, sustained paired and saturated workloads, resubscription under loss and real pruning boundaries remain open. |
| M31 builds | Two isolated offline macOS arm64 builds of the working sources matched byte for byte at SHA-256 `b8503050deb206968e8f90e8edf101f4adecb8557fc87c49631e585e0678be2c`. Ephemeral signing rejected tampered binary and checksums. The Cargo graph included 94 packages including XRPLite. Direct references included libSystem, libiconv and OpenSSL 4. | Repeat from a clean commit on each supported platform. Review transitive native libraries, toolchain runtime, licenses and image package versions. |
| M31 container | Linux arm64 image built locally with 91 Debian packages. The Docker disk initially reported no available space and startup failed. After releasing the test build cache, the persistent test volume and a separate capped 768 MiB memory volume each passed offline Compose startup, liveness, negative readiness, restart, external guard, restore and raw/v1 conversion. | Repeat with normal disk headroom, real network readiness, separate guard device and systemd limits. This test used a separate path on one mount. |
| M32 guides | The checker covered 29 Markdown files, CLI version, samples, links, JSON and deployment settings. Rust tests exercise the documented request and response envelopes. | Independent new-reader walkthrough and validation of the final frozen build remain open. |

The migration and image rehearsals preceded the final retention gauges, amendment countdown and unique staging directories. The new-store trial included those changes. Repeat affected checks for the candidate. Missing observations and prior failures stay visible.

The default release suite passed 257 Rust tests. All 52 Python tests passed. Formatting, Clippy with warnings denied, signature and fixture checks passed. The local dependency audit with cargo-audit 0.23.0 scanned 117 locked dependencies and passed with warnings denied. This covers published advisories only. The larger isolated storage suite passed 11 tests including the synthetic 360,227-entry recovery comparison. Independent pinned catalog regeneration, quorum comparison and five XRPH checks and local mock RPC capacity passed. The optional 73 MB XRPLA archive replay lacked an authorized local segment. The audit manifest self-check covered committed HEAD only.

## Compatibility and discrepancies

* Until 1.0, review the changelog before each upgrade. Proposed 1.x policy uses patch releases for compatible fixes, minor releases for additive functionality and major releases for breaking configuration, RPC, metrics or readability changes. Announce deprecations and migration steps before removal. Unsupported protocol changes can halt fresh service at any version. See [security reporting](../SECURITY.md).
* Target Linux and macOS native builds. CI exercises Ubuntu 24.04 and macOS 15. The image uses Debian bookworm. Record target triples, tested architectures and exact image digests before promising support. No architecture is qualified by a cross-build alone.
* Read-only Mainnet, standard timing, the [server settings](../deploy/xrplite.cfg), API v1 and v2 and storage v0 and v1 are the proposed baseline. External history, account proofs, fetch packs and low latency require separate evidence. Preserve the same policy across [upgrade and rollback](storage.md#upgrading-and-rolling-back).
* **Open CTID discrepancy** · Ledger 109156914 had 97 missing CTIDs on public s1. [Pinned LedgerToJson.cpp lines 125–196](https://github.com/XRPLF/xrpld/blob/fc46e966d221aea0b78d9d3088c5c0be4151b79f/src/xrpld/app/ledger/detail/LedgerToJson.cpp#L125-L196) applies CTID generation after binary and JSON projection when the metadata supplies a transaction index and the ID is encodable. SHA-256 of that unmodified [ISC](xrpld-LICENSE.md) file is `29e8b5f53b01febffb2650e90c6b39d4c3359344a2af4fcbaba56b3212c6f090`. XRPLite retains CTIDs. A second strict public comparison on this working tree failed at ledger 109165370. All 199 binary v2 rows lacked CTIDs. The public build could not be confirmed. Rechecking the commitments and adding only CTIDs from the 199 distinct metadata indices reproduced the XRPLite projection digest. The strict [failure](testing.md#live-checks) remains pending replay on an identified reference. The offline regression uses a synthetic 97-row shape and a different public fixture. Never strip the field to obtain a pass.

## Review register

| Owner | Controls and tests | Sign-off |
|---|---|---|
| Protocol reviewer | [Trust assumptions](trust-model.md), membership and rotation evidence, conflicts, clocks, quorum arithmetic, proofs, amendments, canonical sets and historical limits. Review [source transformations](verification.md) and discrepancy register. | Independent review outstanding |
| Storage reviewer | Both locks, authenticate before replay, guarded decisions, pruning, raw/v1 interoperability, interruptions, backup integrity and trusted guard custody. Review the [failure matrix](v1-implementation-plan.md#m293-expand-the-failure-matrix). | Independent review outstanding |
| Operations reviewer | Unauthenticated RPC and metrics, proxy rules, public outbound sources including GitHub, input and client limits, shutdown, restore permissions, non-root container and systemd confinement. | Persistent-volume and service drills outstanding |
| Licensing reviewer | [Notices](../THIRD_PARTY.md), pins, Cargo and native graph, image packages, redistributed texts and provenance by target. | Required before distribution |
| Documentation reviewer | Follow the [quick start](../README.md#quick-start), inspect a transaction, stop, recover, migrate, downgrade and remove the service while retaining both stores. Record environment, revision, errors and revisions to instructions. | Unfamiliar reader outstanding |

Keep findings private with owner, severity, affected revision, reproduction, fix, regression and independent retest. Block a candidate on an unresolved correctness or exposure defect.

## Rehearsal and verification

Run the [offline checks](testing.md) on a clean checkout and record the source manifest. Compare that manifest using a separate verified checkout. Stage outside the checkout in a new private destination.

```sh
work=$(mktemp -d)
python3 -B tools/audit_manifest.py > "$work/source.json"
python3 -B tools/release_check.py "$work/native" --repeat
(cd "$work/native" && shasum -a 256 -c SHA256SUMS)
(cd "$work/native" && openssl pkeyutl -verify -pubin -inkey test-public.pem -rawin -in SHA256SUMS -sigfile test.sig)
```

Inspect `clean`, compiler, source input hashes and both build hashes in `provenance.json`. Investigate any difference. The rehearsal uses a disposable private key, verifies a signed checksum list, tries a changed binary and tries changed checksums. Its bundled test public key cannot authenticate a release. The SBOM includes the target's normal and build graph and directly referenced native libraries. Gather remaining native dependencies and notices separately. Container base images are pinned by digest. Debian packages still resolve at build time. Capture their exact inventory and image digest for review.

Before an authorized release, verify package, lockfile, help, RPC and image version together. Review the [draft notes](../CHANGELOG.md#unreleased), attach accepted evidence, pin final artifacts and verify signatures using an independently trusted release key. Keep signing credentials out of pull requests and build jobs. Publication and deployment require separate authorization.
