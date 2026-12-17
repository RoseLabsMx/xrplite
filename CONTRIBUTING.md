# Contributing to XRPLite

Start with the [architecture](docs/architecture.md) and [trust model](docs/trust-model.md). Discuss changes to trust roots, supported networks, storage formats or the API before opening a large patch. Report suspected vulnerabilities [privately](SECURITY.md).

* Keep each change focused. Describe the failure or use case and how to reproduce it.
* For verification changes, supply an independent expected result, a pinned source and a negative test. Record fixture provenance, transformations and license terms.
* Bound input sizes, work and retries. Exercise interrupted writes and recovery when changing storage.
* Run the [offline checks](docs/testing.md). Include the platforms tested, any skipped checks and the reason. Live tests are opt-in and must use disposable data and bounded traffic.
* Update the relevant operator guide and examples. Keep identities, local topology, logs and databases out of the repository.

Contribute only material you have the right to share. Original contributions use the project's [MIT license](LICENSE). Retain attribution for third-party work.
