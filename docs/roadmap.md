# Roadmap

The [v1.0 implementation plan](v1-implementation-plan.md) tracks M28 through M32 and separates the source release candidate from [stable release qualification](v1-implementation-plan.md#release-decisions).

| Milestone | Focus |
|---|---|
| [M28](v1-implementation-plan.md#m28-monitoring-and-qualification) | Monitoring correctness, health checks, dashboards and qualification reports |
| [M28.5](amendments.md) | xrpld release checks and amendment response |
| [M29](v1-implementation-plan.md#m29-retention-and-disaster-recovery) | Full retention, backup, restore and failure testing |
| [M30](v1-implementation-plan.md#m30-rpc-compatibility-and-performance) | API compatibility, differential testing and concurrent workloads |
| [M31](v1-implementation-plan.md#m31-security-and-release-engineering) | Security and licensing reviews, builds and release rehearsals |
| [M32](v1-implementation-plan.md#m32-documentation-cleanup) | Documentation cleanup and operator walkthroughs |

See the [current release evidence and outstanding reviews](release.md). Read [M26](m26-results.md), [M27](m27.md), [body storage comparisons](body-storage.md) and [backfill results](backfill-results.md) as historical measurements on their respective builds. Use [installation](installation.md) and [configuration](configuration.md) for current defaults.

## Earlier results and open research

XRPLite is experimental. Further work focuses on the read-only Mainnet node. The [M26 implementation plan](sync-performance-plan.md) covers paired tip measurements, safe historical acquisition and qualification on a two-CPU host. See [baseline measurements and remaining gates](m26-results.md) and [M27 live synchronization results](m27.md).

* Complete [backfill qualification](backfill-results.md) for experimental xrpld fetch packs and optional XRPLA delivery. Target [verified backfill](testing.md#backfill-qualification) at 10 ledgers/s, preferably 15, conditional on peer safety and live synchronization.
* Measure notification and publication latency over wired and wireless networks with independent, colocated reference nodes.
* Measure vote persistence and parent-proof latency on the target volume. Keep the early header experiment disabled pending peer-cost and eligibility testing.
* Qualify sustained synchronization, long retention windows, recovery under resource pressure and transaction lookup accuracy.
* Expand differential coverage of protocol changes and RPC responses.
* Complete independent security and licensing reviews before distributing release binaries or recommending production use.

Signing, participation in consensus, transaction execution and full state replication remain outside scope.
