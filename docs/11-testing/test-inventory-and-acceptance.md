# Test inventory and acceptance criteria

The workspace covers fixed-point types, native ABI/VWAP parity, bypass session/source behavior, latency/impact, matching fidelity, arena/slab/SPSC stress, order-book invariants, PCAP/PCAPNG ingestion, protocol round trips, risk checks, strategy callbacks, and 10M deterministic replay. CI adds loom, allocator-panic, Criterion, and scheduled Miri lanes.

Acceptance for a buyer should require a clean locked build, all applicable tests, digest equality on controlled captures, independent accounting reconciliation, protocol fixtures for target venues, native feature compilation on target hardware, and a license/data-rights review. Passing the repository suite alone is insufficient for production trading approval.

