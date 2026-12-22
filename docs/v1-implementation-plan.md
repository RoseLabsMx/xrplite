# XRPLite v1.0 implementation plan

**Status** · Implementation in progress for M28–M32. See the [evidence register](release.md). Baseline `e38a6e1`, package `0.1.0`, 2026-12-22. Local implementation and qualification results are tracked separately. This plan sets out the work for a source release candidate and the evidence needed for a stable release.

## Release scope

Freeze the read-only Mainnet feature set. Support the autonomous lifecycle, retained ledger and transaction reads, HTTP and WebSocket RPC, WebSocket subscriptions as described in the [API guide](rpc-api.md), and [storage versions 0 and 1](storage.md#body-storage-versions). Keep optional features explicitly identified. The first qualification profile is the server sample with 20 peer slots, standard timing, fetch packs and external history providers off. Compare optional history off and on. Record the effective settings for every run.

Keep low latency opt-in while qualifying the default. The [recent five-minute results](m27.md#higher-peer-limit) used low latency on an earlier build. Same-tip polls were 861/916 and 867/916, both below 95%. The [qualification tool](../tools/qualify_tip.py) flags experimental modes. If low latency is proposed as a supported profile, review its clock and visibility rules separately, version the evaluation criteria and rerun that profile. Preserve the original verdicts.

Keep faster archive delivery, new RPC methods, a second write-ahead log and further codec experiments outside this release. The [backfill targets and peer limits](backfill-results.md#remaining-qualification) still apply to any future throughput claim. A full retention test must demonstrate ordinary verified acquisition and pruning even if no accelerated source is available.

## Delivery order

The 16 numbered sections below define the work. The commands and risk descriptions in this plan refer to the baseline unless explicitly updated. Consult [testing](testing.md) for the current checks. Deliver fixes, tests and the affected operator instructions together. Use the milestone exit checks to decide when to move on.

| Milestone | Deliverable | Dependency and handoff |
|---|---|---|
| [M28](#m28-monitoring-and-qualification) | Reliable monitoring, health checks, dashboards and reproducible reports | Start here. Validate the observer before using its data for release decisions. |
| [M28.5](#m285-xrpld-version-checks-and-amendment-warnings) | Stable release monitoring and authenticated majority warnings | Use M28 alerting and the [response procedure](amendments.md). |
| [M29](#m29-retention-and-disaster-recovery) | Retention, backup, restore and failure drills | Use M28 to measure recovery. Produce a verified full store and disposable test copies for M30. |
| [M30](#m30-rpc-compatibility-and-performance) | API compatibility, differential and concurrent workload tests | Reuse M28 timing and M29 retention boundaries. Freeze the supported API and workload. |
| [M31](#m31-security-and-release-engineering) | Reviewed defaults, reproducible builds and release procedures | Review the M28–M30 changes, build the candidate and rehearse upgrades and rollback. |
| [M32](#m32-documentation-cleanup) | Final operator and developer documentation | Validate the actual candidate commands and examples. Close the documentation review before RC1. |

Start collecting **preliminary** retention and soak evidence as soon as the monitor works. Run destructive drills on separate disposable copies. Keep the clean qualification node independent of interruption tests. Record the exact build used for each result. Repeat affected tests after behavior or configuration changes. Keep the final sustained run on a frozen candidate.

The long tests can outlast the implementation work. Use small deterministic fixtures for development, start the Linux retention run in M29 and begin the rolling comparison in M30. Reserve the independent reference, review capacity and disposable storage early. Record any unavailable resources in the [release decisions](#release-decisions). M32 remains the final implementation milestone.

## M28 Monitoring and qualification

**Goal** · An operator can distinguish process health, trusted readiness, local progress and proximity to a reference. An evaluator can reproduce every reported percentage.

### M28.1 Fix deferred-tip accounting first

* Reproduce the mismatch with the existing [RPC test](../src/node/rpc/mod.rs) `rpc_keeps_only_a_recent_direct_parent_until_due`. The store can be through 49 while `server_info` reports tracking, visible coverage 42–48, validated tip 48 and `deferred_ledgers=1`. Both [monitor_node.py](../tools/monitor_node.py) and [qualification_report.py](../tools/qualification_report.py) rejected this case at the baseline.
* Add failing Python tests first. Track stored and visible sequences independently. Record the explicit deferral count, coverage endpoints, freshness, support and sample times. Require the visible high end to equal the advertised validated sequence for a tracking sample. Validate the stated deferral against a consistent observation. Keep the visible tip as the consumer-facing value in all comparisons.
* Metrics and RPC calls are separate reads. Bracket a discrepancy with a bounded resample, retain the original observation and flag unresolved skew. Never infer a deferral solely from a difference of one. Reject unexplained divergence, missing provenance, coverage holes, quarantine, clock regressions and decreasing progress within a run. Keep restart boundaries explicit.
* Test the parent, the due successor, an ordinary tip advance between reads, missing or invalid deferral, stale tip, quarantine, counter reset and a true gap. Preserve the meaning of older reports. Mark fields unavailable when they cannot be reconstructed.

Start with these offline checks from the repository root using the [test environment](testing.md). Add the paired monitor and report regressions to [test_qualification.py](../tools/test_qualification.py).

```sh
cargo test --offline --locked --release --bin xrplite rpc_keeps_only_a_recent_direct_parent_until_due
.venv/bin/python -B -m unittest discover -s tools -p 'test_qualification.py'
```

### M28.2 Define health and restart behavior

* In [RPC](../src/node/rpc/mod.rs) reuse the existing availability and freshness decisions. A local liveness probe checks that the service responds. A readiness probe requires a fresh validated tip, eligible trust and complete visible coverage. A successful HTTP exchange alone is insufficient. Keep explicit historical availability separate.
* Add a bounded loopback health command to the existing binary for the [image](../Dockerfile) and [Compose service](../deploy/compose.yaml). Propose `xrplite health --config FILE` with a readiness option, defined exit codes, timeout, sanitized diagnostics and no store or guard access. Use liveness for the container check, allow measured startup time and expose readiness to consumers separately. Avoid restart loops during long replay, publisher waits or quarantine.
* Use monotonic process uptime and a process-start indicator. Persist observed restart counts and intervals in the external monitoring history. Report gaps and uncertain restart counts explicitly. Exercise start, replay, tracking, delayed publication, join, repair, failed writer, quarantine and shutdown with synthetic state and an isolated container.

### M28.3 Instrument operations and publish dashboards

* Inventory [existing metrics](rpc-api.md#optional-metrics) first. Reuse the [256-publication window](../src/node/telemetry/latency.rs) and its phase percentiles. Add missing startup duration, time to first fresh response, repair and join duration, writer wait, storage usage and pressure transitions. Keep local support-to-publication timing separate from paired WebSocket arrival delay.
* Sample storage costs off the writer path. Separate journal, segment and guard volume usage, physical read and write counters, logical bytes, CPU, RSS, cgroup memory and throttling. Keep resource readings optional when unsupported. Use bounded samples and fixed metric names without peer, account or transaction labels.
* Compute time to the next reserve threshold outside the node from a documented rolling growth window. Treat short windows, nonpositive growth, resets, migration and compaction as insufficient evidence. Handle shared database and guard filesystems without double counting.
* Add a portable Grafana dashboard and Prometheus alert examples under `deploy/`. Cover missing scrapes, stale or halted service, stalled progress, quarantine, repairs, joins, disk reserves, restarts, latency and resource pressure. Tie each alert to an operator action. Test against normal, absent, reset and failure samples. Keep monitoring optional.
* Exercise worst-case output against the current 12 KiB scrape and 16 KiB monitoring record limits. Update the server tests and every reader together if a measured need justifies changing a bound.

### M28.4 Produce a qualification report

Extend [monitoring](../tools/monitor_node.py), [paired observations](../tools/paired_tip.py) and the [report checker](../tools/qualification_report.py). Version the report schema. Record commit, build profile, effective flags, platform, sampling schedule, denominators, gaps, outages, resets, observed restart intervals and resource peaks. Preserve failure records through interruptions. Recompute verdicts from counts. A partial run can be useful diagnostically and must stay marked incomplete.

**Exit checks** · Run the Python monitoring, qualification and paired-tip suites, the Rust RPC and telemetry suites and a disposable Compose smoke test. Require the legitimate deferral to pass while false deferrals, bad identities and silent sample loss fail. Demonstrate an alert firing and clearing. Produce a short sample report with an explicit short-window verdict.

### M28.5 xrpld version checks and amendment warnings

Check the official stable release every six hours with an explicit opt-out. Compare numeric versions to the pinned xrpld registry. Isolate network failures from acquisition and preserve the last success. Warn independently on unreviewed majorities in verified parent state. Test malformed releases, outages, recovery, majority changes and activation refusal. Assign review, implementation, differential checks, rollout and escalation deadlines using the [amendment procedure](amendments.md).

## M29 Retention and disaster recovery

**Goal** · Recover a complete, verified store using a documented procedure under realistic storage and resource constraints.

### M29.1 Establish the retention baseline

* Use the [server profile](../deploy/xrplite.cfg) on a disposable Linux volume. Record filesystem, space, CPU quota, memory limits, node build, database version and effective retention policy. Exercise the systemd and Compose configurations separately. The service has a 5 GiB memory limit and Compose allows 8 GiB. Keep observed process RSS below 6 GiB and respect the tighter environment.
* Follow an empty start through both 360,000 ledgers and 15 days of history, including the strict cutoff, protected predecessor and successors. Observe multiple complete 256-ledger retirements. Check that retained coverage remains continuous, locators resolve, pruned requests are unavailable and guarded trust history survives. Record time to first tip, time to both floors, growth after pruning and any stalls.
* Measure cold and warm recovery separately. Split journal authentication, replay, index rebuild, body checks, trust refresh and first successful fresh RPC. Track index memory per million locators, CPU, peak RSS and physical reads and writes at equivalent durability. Label warm synthetic tests separately from full-volume results.

### M29.2 Build and test coordinated backup and restore

* Implement a stopped-store workflow for native and Compose installations. Inventory the active journal, segments, protected identity, publisher state, configuration binding and guard, including a separately mounted guard. Use exclusive ownership throughout the snapshot. Refuse an active writer, unexpected links, missing components, unsafe permissions and incomplete prior backups.
* Run `verify-store` before copying. Stage to a private destination, verify file lengths and checksums, sync before publishing the backup and keep the last verified copy on failure. Protect the private manifest and identity. Exclude raw captures, keys and paths from reports. Never copy a changing live store file by file.
* Restore into fresh isolated paths with the same policy. Compare the restored data with the independently trusted guard and source summary. Reject a stale pair when a newer protected head exists. Never replace the trusted guard to force a match. If guard continuity cannot be established, preserve the evidence and document a fresh bootstrap in separate paths.
* Verify offline before permitting any live trial. Check known ledger and transaction lookups, provenance, retained limits and recovery time. Prevent simultaneous use of the same overlay identity. Rehearse an incomplete backup, wrong guard, stale journal, damaged segment and interrupted restore.

### M29.3 Expand the failure matrix

| Fault on disposable storage | Required result |
|---|---|
| Returned short write, zero progress, disk full or sync failure | Writer withholds unsafe coverage. No partially guarded vote group or lost committed conflict. |
| Actual space exhaustion on a capped test volume, including a separate guard | Pause and resume at the [documented reserves](storage.md#retention). Preserve room for evidence. Never fill the host root volume. |
| Process exit or VM power interruption during append, guard replacement, repair, conversion, compaction or retirement | Reopen under both locks, authenticate before replay and verify the visible state. Record process and power tests separately. |
| Missing or damaged siblings, failed read during replacement, changed compressed length | Keep readable neighbors intact. Block incomplete coverage and resume only after verified repair. |
| CPU throttling, memory pressure, slow disk, disconnected source or stale lists | Bound work, keep live priority and preserve trust checks. Record time to recover, unresolved stalls and any OOM events. |

Extend the [fault injector](../src/node/storage/fault.rs), [interruption tests](../src/node/storage/chain/maintenance/tests.rs) and [conversion tests](../src/node/storage/chain/replace/tests.rs). Repeat deterministic failures on fresh stores and interrupt recovery itself. Test raw → v1 → raw with new admissions, partial conversions and the actual previous reader. Check protected head equality across offline conversions and the expected independent advancement during live operation.

**Exit checks** · Deliver a verified backup and restore rehearsal, a fault-by-fault report and a retention timeline. Record time to recovery and the most recent recoverable ledger for each drill. Require zero exposed gaps, lost guarded evidence or incorrect reads. Track unexecuted device and full-volume tests as open release work.

## M30 RPC compatibility and performance

**Goal** · Consumers can rely on documented responses while the node follows Mainnet, backfills, prunes and recovers.

### M30.1 Freeze the supported contract

* Build a table from the [API guide](rpc-api.md) and the [dispatcher](../src/node/rpc/mod.rs). Cover method, transport, API version, selectors, response types, error codes, freshness requirements, size caps and feature flags. Include disabled optional account proofs, unsupported methods, invalid combinations and unknown parameters.
* Turn the examples into executable tests against pinned fixtures. Check HTTP result envelopes and WebSocket responses and pushes separately. Exercise binary and expanded ledger reads, transaction bytes and metadata, ordering, provenance, hash and sequence lookup, full transaction IDs and compact transaction IDs.
* Resolve the [strict CTID comparison discrepancy](testing.md#live-checks) on ledger 109156914 against the pinned xrpld reference. Preserve the 97-row regression. Compare header, root, transaction and metadata bytes, field presence and JSON types independently. Fix confirmed projection errors or document an intentional difference and its compatibility impact. Retain the strict result even when the underlying commitments agree.

### M30.2 Run reproducible differential comparisons

Extend [check_node.py](../tools/check_node.py), [ledger_digest.py](../tools/ledger_digest.py) and [qualification_report.py](../tools/qualification_report.py). Verify the reference version, Mainnet identity and retained range before starting. Require a separately authorized independent reference for large runs. Fail if it is unavailable. Never fall back to shared public services for bulk comparisons.

1. Start with independent fixtures and a bounded live sample. Include representative transaction classes, empty and large ledgers, amendment boundaries and past discrepancies. Check versions 1 and 2 explicitly. Preserve the existing binary v2 and expanded v1 comparison as a named baseline.
2. Run the long comparison in resumable consecutive ranges. Persist the last complete binary/expanded pair, its parent linkage, revision and reference metadata. Reject gaps, duplicates, conflicting hashes and partial pairs. Resume by rechecking the boundary. Stream results to bounded private files and emit aggregate summaries.
3. Target 1,000,000 distinct consecutive ledger pairs across the campaign. The ordinary store retains roughly 360,000 ledgers by count before time and safety margins. Start inside the shared retained range, compare ahead of pruning and continue as new ledgers arrive. Do not assume a 30-day window alone contains a million new closes. Keep the comparison running if more history is needed.
4. Track exact matches, documented API differences, unsupported sizes, failures, retries and missing responses separately. A skipped or oversized ledger cannot fill a gap. A continuity checker alone cannot establish equality. Stop on conflicting identities or commitments and investigate before proceeding.

### M30.3 Test lookups, streaming and contention

* Compare `tx` and `transaction_entry` with independently selected expected rows at the oldest retained sequence, segment boundaries, the tip and random positions. Exercise ID-prefix collisions, missing indices, out-of-range requests, pruned data, a pending join, damaged bodies and restarts. Require complete coverage for any claim of absence.
* Test slow readers, backpressure, dropped sockets, resubscription, snapshot handling, deferred closes, stale trust and shutdown. Verify client cursor recovery by fetching missing retained ranges explicitly. Record duplicates and gaps separately. Do not promise replay of missed WebSocket events.
* Build a fixed, bounded indexer workload from synthetic or public fixtures. Document concurrency, method mix, request rate, response sizes, run duration and timeout policy. Fit the server sample's 12 connection slots including monitoring. Exercise saturation separately. Record p50/p95/p99 per method, errors, writer lock waits, commit latency, CPU, RSS and storage traffic.
* Compare live-only, live with history, and history plus concurrent client traffic on equivalent hosts. Reuse [paired windows](testing.md#sustained-history-comparison) and the [offline comparison](../tools/compare_tip_windows.py). Confirm a real backlog and durable progress throughout the loaded intervals. Investigate lock contention before changing synchronization. Preserve the single writer and recheck coverage after operations that release locks.

**Exit checks** · Deliver a supported-method matrix, fixture regressions, the discrepancy register, a reproducible short comparison and loaded results. Require zero incorrect validated responses and zero unexplained mismatches in supported cases. Keep the long comparison count and sustained performance verdict separate from the short checks.

## M31 Security and release engineering

**Goal** · A reviewer can establish what was built, what it supports, how it was tested and how an operator can safely revert.

### M31.1 Review defaults and operational boundaries

* Inventory listeners, metrics, trusted proxy behavior, outbound sources, data and guard paths, identity protection, filesystem permissions and container privileges. Map each to an existing control, test and remaining risk. Review bounded inputs, per-client work, timeouts and shutdown under load.
* Propose loopback bindings for new native local examples and host-only port publication for Compose. Keep the container's internal listener reachable by the published port. Show an explicit remote deployment profile with restricted access. Document the behavior of existing configurations that omit `ip` before changing defaults. Test both IPv4 and IPv6 host handling and proxy restrictions.
* Exercise the [systemd unit](../deploy/xrplite.service), [Compose file](../deploy/compose.yaml) and [Dockerfile](../Dockerfile) with non-root ownership, private persistent storage, separate guard mounts, clean shutdown, health probes and restart. Ensure troubleshooting never suggests resetting a guard or deleting a data volume.

### M31.2 Prepare independent reviews

* Prepare an audit package from a clean commit using [audit_manifest.py](../tools/audit_manifest.py). Include the scope, threat model, policy pins, source transformations, tests, unresolved discrepancies, dependency inventory and build instructions. Verify the manifest in a second checkout. A self-check against the same checkout establishes consistency only.
* Arrange independent review of membership, rotations, revocations, conflicts, clocks, quorum, proofs, amendment handling, canonical transaction sets, replay, migration, transport and resource bounds. Record findings privately with owners, severity, remediation, regression coverage and independent retest. Follow [security reporting](../SECURITY.md).
* Inventory actual linked and bundled dependencies per artifact, including native libraries, toolchain runtime and image packages. Collect license texts, attribution and provenance under [third-party notices](../THIRD_PARTY.md). Obtain independent licensing review before binary or image distribution.

### M31.3 Build, verify and rehearse the release

1. Extend [CI](../.github/workflows/ci.yml) with offline compatibility and migration checks, a container lifecycle test using disposable volumes, health and alert tests, documentation checks and a release dry run. Retain Linux and macOS tests, pinned actions, the lockfile, dependency audit and fixture checks. Keep opt-in network campaigns separate from ordinary pull requests.
2. Define the supported OS and architecture matrix from builds actually tested. Pin toolchain, dependency, base image and build inputs. Record source revision, lockfile and toolchain digests, build flags, native dependencies, OS packages and image digest. Compare two clean builds for each target and investigate differences before claiming reproducibility.
3. Prepare checksums, a software bill of materials, provenance, notices and verification instructions per artifact. Dry-run signing with test credentials in an isolated job. Keep release credentials outside builds and pull requests. Test rejection of tampered or mismatched artifacts. Use explicit version tags and immutable image digests.
4. Define compatibility and support policy for SemVer, configuration, API versions, metrics, storage formats and security fixes. Rehearse upgrades from the raw baseline and a v1 database. Check the Compose project and volume identity, stop the writer, verify, back up, migrate, restart, then roll back with the new binary before testing the older reader. Include insufficient free space and partial failures.
5. Draft release notes with supported profiles, compatibility changes, known issues, qualification results and rollback steps. Verify package, lockfile, CLI, RPC and image version strings together when preparing the actual candidate. Keep tagging, signing with release keys, publication and deployment separate from the dry run.

**Exit checks** · Produce a clean build matrix, review register, draft compatibility policy and successful install, upgrade, verification and downgrade transcripts using disposable stores. Keep independent approval status explicit. No release artifacts are published by this milestone.

## M32 Documentation cleanup

**Goal** · A new operator can install, run, inspect, recover, upgrade and remove the node safely. A contributor can find the verification rules and reproduce the relevant checks.

### M32.1 Inventory and reorganize

| Audience | Primary documents | Cleanup |
|---|---|---|
| Evaluator | [README](../README.md), [installation](installation.md) | Concise scope, supported profiles, native and Docker quick starts, first validated read and clean stop. |
| Operator | [Configuration](configuration.md), [operations](operations.md), [storage](storage.md) | One defaults table, port mappings, monitoring setup, alerts, pressure thresholds, recovery, backups, upgrade and downgrade decision tree. |
| Client developer | [RPC API](rpc-api.md) | Transport and version matrix, valid examples, coverage semantics, cursor recovery, limits, error handling and compatibility exceptions. |
| Contributor or auditor | [Architecture](architecture.md), [trust model](trust-model.md), [verification](verification.md), [testing](testing.md) | Trust boundaries, publication and repair order, source pins, negative tests, reproducible commands and evidence requirements. |
| Release maintainer | [Roadmap](roadmap.md), [changelog](../CHANGELOG.md), [security policy](../SECURITY.md), [notices](../THIRD_PARTY.md) | Current support status, migration requirements, release checklist, review outcomes and known limitations. |

Identify duplicates and pick one authoritative location per rule. Separate historical M26/M27 and backfill experiments from current instructions. Preserve prior measurements, failed comparisons, fixture provenance, licenses and useful incoming links. Add a guide to historical reports. Keep current results tied to their revision, platform, workload and sample count.

### M32.2 Test the documentation

* Check relative links, anchors, code blocks, sample configurations, CLI help, versions, ports, paths, volume names, user IDs and example responses in CI. Validate JSON and exercise RPC examples against fixtures. Use an explicit allowlist for runnable examples. Do not execute arbitrary Markdown snippets.
* Rehearse a clean native install and Compose install, fresh sync, readiness check, transaction lookup and shutdown. Repeat the stopped-store backup, verify, upgrade and rollback paths including a separate guard. Verify recovery guidance for low disk, stale lists, quarantine and a damaged segment.
* Ask a reader unfamiliar with the implementation to follow the quick start and recovery guide. Record every stumbling block. Resolve contradictory defaults, stale experimental claims, broken references and unsafe commands. Keep screenshots and logs free of identifying information.

**Exit checks** · All supported workflows have a tested entry point and a documented failure path. Prepare a documentation review checklist with build identifiers and skipped environments. Freeze the candidate guide before RC1. Refresh only release-specific results and corrections as RC testing progresses.

## Release decisions

These are proposed acceptance criteria. Record a verdict of **pass**, **fail**, **incomplete** or **unrun** for each check, with a link to the evidence. Never convert a missing observation into a successful sample.

### Candidate stages

| Stage | Required evidence | Decision |
|---|---|---|
| `1.0.0-rc.1` | M28–M32 implementation, offline suites, short paired and loaded checks, disposable restore and rollback, release dry run and documentation rehearsal. List open reviews and long campaigns. | Freeze a source evaluation candidate. Hold if there is an unresolved correctness, data-loss or unsafe exposure defect. Keep experimental status visible. |
| `1.0.0-rc.2` or later | Review RC1 results, fix regressions, rerun affected checks, repeat upgrade and downgrade and record remaining work. | Use another candidate when fixes change the build. Restart affected sustained campaigns on the new candidate. |
| `1.0.0` | All stable criteria below, complete independent security and licensing reviews, reviewed compatibility policy and verified artifacts. | Sign off against the final revision and documented profile. Any failed or incomplete criterion remains open. |

The [project roadmap](roadmap.md) requires independent security and licensing review before distributing release binaries or recommending production use. This includes prebuilt RC images. Keep source evaluation, distribution approval and deployment authorization distinct.

### Stable qualification matrix

| Area | Proposed pass condition | Evidence |
|---|---|---|
| Correctness | Zero incorrectly validated ledgers, conflicts accepted, false absence claims or silent losses of guarded evidence. Zero unexplained supported API differences. | M29 fault matrix, M30 fixtures and comparison register. |
| Continuity | 30 consecutive days of monitoring on the frozen candidate. Record each scheduled observation, gap, restart, stall and unavailable interval. Apply the strict continuity checker separately from percentage-based service measurements. | M28 monitor log and independent report. A gap invalidates a claim of continuous observation. |
| Differential coverage | 1,000,000 consecutive distinct ledger pairs with parent continuity, complete commitments and both response forms checked. | M30 comparison logs, strict verdicts and discrepancy review. |
| Paired availability | ≥95% same tip, ≥99.9% fresh availability, ≥99.9% at most one ledger behind and ≥99.9% matching stream events. Zero conflicting identities or close times. | [M27 qualification](testing.md#m27-tip-qualification) on the candidate profile. Record missed polls, timing skew, stream gaps and reference health. |
| Consumer latency | Signed first-receipt delay median ≤200 ms, p95 ≤750 ms, p99 ≤2 s. Additional loaded p95 ≤250 ms versus matched live-only runs. | Three pairs of one-hour live-only and history windows with the same host, reference and client workload. Report each window and a separate representative indexer trial. |
| Capacity | Both retention floors, repeated pruning and verified lookups under concurrent load. RSS <6 GiB, one to two CPU cores targeted, no OOM or violation of tighter deployment limits. | M29 full-store timeline and M30 load report including disk growth, reads, writes, throttling and peak usage. |
| Recovery | Verified restore, raw and v1 interoperability, interruption, actual disk pressure and isolated power-loss trials. No publication before checks pass. | M29 and M31 drill records with time to safe availability, any unrecovered work and reproducible rollback steps. |
| Distribution | Security and license findings dispositioned, release blockers closed and retested, artifact verification and documented operator workflows successful. | M31 review and build records, M32 sign-off. |

Use the existing [paired observer](../tools/paired_tip.py) and [comparison script](../tools/compare_tip_windows.py) to evaluate windows. Invalidate and repeat windows with reference faults, missing measurements, incompatible flags or clock ambiguity. Retain the original failures. Keep the 30-day monitor, one-hour comparisons and long ledger comparison as three separate results.

### Working agreement

* For each change, include its milestone item, scope, owner, baseline revision, negative test, measured result, limitations and rollback. Update the [offline checks](testing.md) with any new commands. Run the relevant offline, interruption and differential suites before merging. Use independent pinned expectations for protocol changes.
* Keep a release evidence index by candidate revision. Store only sanitized summaries in the repository. Keep detailed observations and backups private. Exclude keys, private addresses, identities and raw captures. Report unavailable environments, skipped checks and external dependencies explicitly.
* Use one Rust package, one live writer, both storage locks and the current trust and acquisition limits. Keep live work, joins and repairs available. Monitoring and reference results cannot grant authority. Stop a trial on a conflicting identity, integrity failure or unsafe resource pressure and preserve the evidence.
* Use isolated, disposable storage for destructive work. Keep public checks opt-in, bounded and rate limited. Obtain explicit authorization before contacting private infrastructure, using a controlled reference, deploying or pushing. Prepare external review and release materials locally until authorized.

Track progress against the [release evidence register](release.md). Leave any gate without sufficient evidence open.
