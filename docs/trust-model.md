# Trust model

A validated response means that the local node accepted the ledger under its Mainnet policy and checked the complete body. It does not establish that XRPLite independently executed the transition or saw every network message.

## Assumptions

* Operators trust the two publisher master keys in [policy.rs](../src/node/policy.rs), their association with Mainnet and sufficient honest overlap among eligible validator sets.
* The host clock is synchronized, signed updates arrive in time, and the host protects the journal, guard and binaries. An isolated view can hide a revocation or competing ledger. Multiple peers reduce exposure to isolation without proving timely delivery.
* The reviewed wire formats and amendment rules apply. A validation alone does not identify the network. Bootstrap and new anchors check a Mainnet fingerprint at ledger 109037056 through a parent LedgerHashes proof. This fingerprint alone authorizes no later ledger.

The GitHub [release check](amendments.md) is advisory. A majority in a verified parent can trigger a warning. It cannot enable a rule or relax the rejection of an unsupported activation.

## Authorization

Both publishers must refresh successfully. A validator needs membership under the configured threshold, a valid delegation and a current eligible signed vote. Duplicate deliveries and rotated keys cannot increase a master's weight. The collector excludes equivocators and halts on evidence that makes conflicting certificates possible. Expired trust, clock gaps and insufficient diversity block progress. The node must recover fresh evidence before resuming.

A peer can deliver another node's validation. A low sequence in [peer diagnostics](operations.md#diagnosing-low-peer-sequences) does not identify the signer or establish equivocation. The collector ignores votes it cannot link to a listed master. Diagnostics never exclude a master, change the quorum denominator or bypass conflict checks.

The live quorum is at least the configured floor and uses the larger of 80% of enabled validators and 60% of trusted validators, rounded up using the reference implementation's binary32 products. Negative UNL exclusions require authenticated parent state. Preliminary support can start acquisition but cannot authorize a commit.

## Historical limits

A directly supported ledger has a local vote decision. An older ledger may be authenticated only by its exact link to a supported descendant. Query `ledger_provenance` to distinguish them. Ancestors do not acquire historical validator votes or independent execution checks through backfill.

A separate guard can detect data rollback only while the guard remains protected. An attacker able to roll back both locations together can defeat that protection. The default local guard shares the database's failure domain.
