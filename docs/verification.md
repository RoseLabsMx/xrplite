# Ledger verification

1. Resolve configured public seeds and establish signed, outbound XRPL sessions. DNS and peer advertisements supply candidates only. A signed session authenticates its holder, without granting validator authority.
2. Check signed publisher updates and manifests. Collect current full validations by sequence, ledger hash and eligible master. Require at least two recently active public subnets for live progress.
3. Start with consecutive supported rounds. For each selected ledger recompute the header digest and check the sequence, parent digest, parent time and increasing close time. A direct successor can reuse its authenticated local parent.
4. Verify proofs against the parent state root for the Negative UNL and Amendments objects. Check the network fingerprint when anchoring. Recheck enabled votes, conflicts and rule continuity at commit. An enabled amendment must not disappear. Unsupported rules block affected checks.
5. Acquire the complete transaction and metadata set. Recompute transaction identifiers, reject duplicates and compare the canonical SHAMap root with the header. A missing response cannot establish an empty ledger.
6. Commit durably. If the new anchor leaves a gap, stage it until verified parent links connect it to retained coverage. Never publish the gap as complete.

## Network scheduling

The writer uses one active acquisition route. On the first socket timeout it can try a different eligible IP after 200 ms if trust and diversity remain sufficient. A failed alternate returns to normal backoff. Peer cooldowns remain in force. Storage, clock, proof and signature failures do not qualify for prompt failover.

History uses up to three speculative lanes with ordered checks and commits. Requests are spaced by at least 125 ms on a session and 85 ms across history sessions. Supported live work stops new optional history batches. Required joins and repairs take priority. HTTP and WebSocket fallback can supply matching bodies only. A fallback cannot supply trust.

See [testing](testing.md) for the independent signature, protocol and quorum comparisons.
