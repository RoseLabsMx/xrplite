# Verification fixtures

These files are test inputs. They never initialize trust or populate a running node. Synthetic data was prepared independently of the production encoder. The [checksum list](SHA256SUMS) covers the input bytes.

## Public XRPL observations

The captures below are binary or text extracts of public Mainnet protocol messages, obtained from s1.ripple.com on 16–17 December 2026. No third-party SDK fixture or private key is included. No separate license was identified for the public ledger facts.

| File | Source and transformation |
|---|---|
| 109037288.bin, 109037289.bin | Hex-decode the API v2 ledger header. Each contains 118 bytes. Expected hashes in mod.rs are from the provider. |
| 109037289.txt, 109053423.txt | Binary ledger API v2. The first line holds the header. Subsequent lines hold transaction and metadata blobs. The 109037289 extract includes a trailing ledger or transaction hash on each line. Fields use ASCII hex separated by spaces. |
| 109037289.val | Hex-decode the original WebSocket validation message, preserving all signed bytes. |
| live-alternates.hex | Two full validation events whose signed hashes differed from the observed ledger close. Each row holds sequence, observed close digest and validation bytes. |
| missing-ledger.json | Unmodified HTTP response to a request for ledger 1. |

## Synthetic controls

* `chain.jsonl` holds three synthetic API v2 replies. Independent Python SHA-512 calculations produced the hash expectations.
* `signatures.json`, `policy.json` and `votes.json` exercise delegation, rotation, expiry, quorum, equivocation and malformed evidence. The Python and OpenSSL controls include deliberately invalid structures with genuine signatures.
* `state-path.hex` contains 65 encoded nodes generated with an independent xrpld 3.5.0 SHAMap implementation. Each uppercase-hex line is one node.
* `rpc.json` supplies synthetic signed history for ledgers 42–49. Ledger 43 uses the public pairs from 109037289 in reverse order. Ledgers 44–46 exercise failure, account creation and deletion. Other bodies are empty.

Use `python3 tools/check_signatures.py` for independent signature checks. For a header, prefix its raw bytes with `4c575200`, compute SHA-512 and compare the first 32 bytes with the expected ledger hash.
