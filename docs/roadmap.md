# Roadmap

XRPLite is experimental. Further work focuses on the read-only Mainnet node. The [M26 implementation plan](sync-performance-plan.md) covers paired tip measurements, safe historical acquisition and qualification on a two-CPU host. See [baseline measurements and remaining gates](m26-results.md) and [M27 live synchronization results](m27.md).

* Evaluate [backfill throughput](testing.md#backfill-qualification) at 10 ledgers/s, preferably 15, conditional on peer safety. Current public overlay budgets rule out these rates for nonempty ledgers. Investigate consented bulk delivery with independent verification before considering higher throughput.
* Measure notification and publication latency over wired and wireless networks with independent, colocated reference nodes.
* Measure vote persistence and parent-proof latency on the target volume. Keep the early header experiment disabled pending peer-cost and eligibility testing.
* Qualify sustained synchronization, long retention windows, recovery under resource pressure and transaction lookup accuracy.
* Expand differential coverage of protocol changes and RPC responses.
* Complete independent security and licensing reviews before distributing release binaries or recommending production use.

Signing, participation in consensus, transaction execution and full state replication remain outside scope.
