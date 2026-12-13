# TickLock documentation

This documentation set is an implementation guide and due-diligence record for the headless TickLock deterministic limit-order-book replay engine.

## Start here

1. [`01-overview/product-and-capability-overview.md`](01-overview/product-and-capability-overview.md) — scope, users, and verified boundaries.
2. [`02-getting-started/build-and-quickstart.md`](02-getting-started/build-and-quickstart.md) — prerequisites, build, and first replay.
3. [`03-architecture/system-architecture.md`](03-architecture/system-architecture.md) — crates, data flow, determinism, and ownership.
4. [`10-api-reference/README.md`](10-api-reference/README.md) — public Rust, C ABI, Python, and CLI surfaces.
5. [`11-testing/validation-and-reproducibility.md`](11-testing/validation-and-reproducibility.md) — test gates and evidence.
6. [`16-technical-due-diligence/executive-technical-summary.md`](16-technical-due-diligence/executive-technical-summary.md) — acquisition-oriented assessment.

The topic lists supplied in the repository handover have been consolidated where the implementation does not warrant a separate document. For example, protocol support and its limitations are covered together in `05-market-data/ingestion-and-protocols.md`; there is no separate FIX engine to document as implemented.

