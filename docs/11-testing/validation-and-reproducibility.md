# Testing and validation

Required gates are documented in [`TEST.md`](../../TEST.md). The validated Windows run included formatting, locked workspace check/build/test, strict all-target clippy, all-features check, order-book invariants, ingest harness, full determinism integration tests, and the exact 10M test. The CI workflow additionally runs loom, allocator panic, Criterion, and scheduled Miri on Ubuntu.

Reproducible evidence must record commit, toolchain, OS/kernel, CPU, enabled features, capture hash, event count, seed, pinning, and command output. A green test suite does not validate unlicensed data, venue rule completeness, native hardware, or production risk equivalence.

