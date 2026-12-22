# Body storage comparison

[Version 1](storage.md#body-storage-versions) compresses one complete body at a time. The [offline tests](../src/node/storage/chain/body_cost.rs) measure the production layout and the earlier experimental codecs separately. Independent frames allow a lookup to read a single ledger. A larger block spanning several ledgers would have different costs.

## Version 1 measurements

Run the production layout comparison alone with a private `TMPDIR` on the target volume.

```sh
cargo test --offline --locked --release --bin xrplite versioned_body_cost -- --ignored --nocapture --test-threads=1
```

Four alternating rounds used 128 bodies built from the two pinned fixtures on macOS arm64. Each method timed 512 synced writes, 1,536 shuffled warm reads and 12 warm storage reopens. Both journals used 161,732 bytes. The disposable records have no ledger authority. The test includes index rebuild and body integrity checks and excludes live validation and network catch-up.

| Method | Segment bytes | Allocated bytes | Write p50 / p95 (ms) | Read p50 / p95 (µs) | Restart p50 / p95 (ms) |
| --- | ---: | ---: | ---: | ---: | ---: |
| Raw | 17,082,816 | 17,465,344 | 15.934 / 18.197 | 244 / 468 | 9.261 / 14.951 |
| Version 1 | 6,947,464 | 7,819,264 | 16.897 / 19.106 | 267 / 472 | 10.798 / 19.815 |

Version 1 saved 59.3% of segment length and 55.2% of allocated space in this sample. Mean write CPU increased from 2.195 to 2.851 ms, read CPU from 247 to 257 µs and restart CPU from 10.401 to 12.783 ms. The versioned reader decompresses before checking the original digest. The prototype below hashed compressed bytes on restart. Its restart timings do not predict version 1 startup time.

In a [separate migration trial](testing.md#body-migration-and-rollback), 96 distinct Mainnet bodies took 10,952,693 bytes before migration and 4,585,691 bytes after, a 58.1% reduction. This short run cannot establish longer-term savings or physical device traffic. Measure cold reads, full retention, live traffic and separate device read and write counters at equivalent durability on the target Linux volume.

## Reproducing the experimental codec comparison

The offline run alternates the two pinned transaction sets for 128 bodies, changing sequence numbers to exercise the index. The synthetic headers have no authority. Use a private scratch volume for TMPDIR and run the benchmark alone.

```sh
cargo test --offline --locked --release --bin xrplite body_storage_cost -- --ignored --nocapture --test-threads=1
```

For distinct bodies, the following opt-in trial connects to public Mainnet peers. It interrupts a disposable node, checks and compacts the journal, then restarts the node. After clean shutdown the runner passes its database to the offline benchmark. No extra body requests are made. The runner removes the temporary store on exit.

```sh
cargo build --offline --locked --release
.venv/bin/python -B tools/observer_soak.py --online --restart --abrupt --compact --body-cost --seconds 180
```

The test takes both locks in read-only verification mode. It checks the policy, evidence and retained bodies, then selects the newest complete ledgers in descending order, up to 192 bodies or 96 MiB of raw body frames. Fewer than 16 samples fails the run. Each codec gets the same inputs in fresh scratch directories. Summaries contain counts, timings and sizes only.

## Prototype method

Four rounds rotate the starting codec. Each codec runs once in each position. The methods use raw frames, LZ4 blocks and Zstandard frames at levels 1 and 3. There is no cross-ledger dictionary. A body stays raw if the compressed bytes plus four bytes for the guarded original length would not save space.

* **Durable write** includes full transaction commitment verification, body encoding, compression where applicable, segment write and sync, directory sync, transaction locators, journal sync and atomic guard replacement with file and directory syncs. Before writing a compressed body the test decodes it and checks every byte against the original. The guarded digest covers the stored bytes.
* **Warm restart** includes both journal passes, index reconstruction and the ordinary retained-body digest scan. The test reopens each store three times. Its records use a reserved invalid event tag. Normal node replay must reject the store. The timing excludes validator evidence, network catch-up and process startup.
* **Random read** opens and seeks once per body in a reproducible shuffled order after each restart. Compressed reads check the stored digest before bounded decompression. All reads verify the canonical transaction root and locator checksum. The test compares every returned transaction and metadata pair with its source after timing the lookup.
* **Accounting** separates elapsed and process CPU microseconds for each phase. Mean CPU per operation divides `cpu_us` by `samples` and includes the test's comparison work. File lengths and allocated blocks are separate. Allocation is the last round's segment block count times 512 bytes. It can vary with the filesystem. Neither measurement gives physical device traffic.

## Prototype Mainnet sample

On 2026-12-22 the public trial above recovered 99 retained bodies after the forced stop. Both offline verification passes found zero repairs. Packing reduced the guarded journal from 558,720 to 259,675 bytes with the guard and all 8,163,356 body bytes unchanged. The node resumed tracking and the last sample reported 220 retained bodies. The offline comparison used 192 distinct ledgers from the stopped node on macOS arm64 with Rust 1.100.1 in release mode.

All 192 bodies benefited from each codec. Savings below use segment lengths. The extra guarded length field added 768 bytes to each compressed trial's journal. These test journals contain the body index only and exclude the live node's trust history.

| Method | Segment bytes | Saved | Allocated segment bytes | Journal bytes |
| --- | ---: | ---: | ---: | ---: |
| Raw | 19,571,619 | 0% | 19,812,352 | 204,476 |
| LZ4 | 9,938,297 | 49.2% | 11,804,672 | 205,244 |
| Zstandard 1 | 8,452,556 | 56.8% | 9,170,944 | 205,244 |
| Zstandard 3 | 8,160,615 | 58.3% | 8,945,664 | 205,244 |

Each row covers 768 synced writes, 2,304 warm random reads and 12 warm storage restarts. Elapsed times show p50 / p95. CPU times are means per operation. Restart p95 is the largest of only 12 samples. The digest scan can use multiple cores.

| Method | Write (ms) | CPU (ms) | Read (µs) | CPU (µs) | Restart (ms) | CPU (ms) |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Raw | 16.877 / 19.947 | 2.107 | 114 / 467 | 179 | 5.192 / 12.338 | 11.863 |
| LZ4 | 16.935 / 19.997 | 2.334 | 142 / 541 | 211 | 2.755 / 8.328 | 6.161 |
| Zstandard 1 | 16.956 / 19.914 | 2.448 | 144 / 540 | 215 | 2.430 / 6.309 | 5.249 |
| Zstandard 3 | 16.907 / 20.005 | 2.645 | 142 / 541 | 212 | 2.349 / 6.598 | 5.091 |

The separate offline run with two repeated fixtures used 17,082,816 raw bytes. LZ4 saved 51.9%, Zstandard 1 saved 59.3% and Zstandard 3 saved 60.8%. Count that run as a reproducibility check. The distinct Mainnet bodies are more informative for sizing.

The prototype led to the choice of Zstandard level 1. In this sample it saved 56.8% of segment length and 53.7% of allocated bytes. Level 3 saved a further 1.5 percentage points at 8% more write CPU than level 1.
