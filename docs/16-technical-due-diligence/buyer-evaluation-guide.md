# Buyer evaluation guide

1. Inspect the commit, manifests, license, `Cargo.lock`, native build scripts, and crate API pages.
2. Build in a clean environment with the locked commands in `TEST.md`.
3. Run unit/integration/stress tests and retain logs.
4. Generate synthetic captures and compare default/OBIM digest pairs.
5. Replay a buyer-provided compatible PCAP after recording its hash and rights.
6. Validate order-book/matching behavior against independent fixtures.
7. Reconcile fills, fees, inventory, and P&L independently.
8. Integrate a test strategy through Rust, ABI, or Python and verify lifetime/error behavior.
9. Repeat latency/seed/feature sweeps and inspect allocation counters.
10. Review unsafe/FFI/plugin code and run buyer-approved advisory, sanitizer, and license tooling.
11. Validate Linux native paths on target hardware rather than relying on Windows stubs.
12. Resolve commercial licensing, data entitlements, support, and source-transfer terms separately.

Acceptance requires evidence for each step; a green workspace build is necessary but not sufficient.

