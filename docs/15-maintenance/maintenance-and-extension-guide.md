# Maintenance and extension guide

Navigate from `sim_runner/src/engine.rs` for orchestration, `packet_ingest` and `protocol_codecs` for input, `order_book`/`matching_sim` for state and fills, `latency_impact` for scheduling, `risk_guard` for gates, and `strategy_abi` for external integration. Add a protocol by defining bounded normalized decoding and fixtures; add a matching policy behind the existing allocation-policy boundary; add a strategy through `ExecutionStrategy` and zero-allocation tests.

Dependency changes require a reviewed lockfile update, license/advisory review, all-feature checks, and documentation updates. Native changes require ABI/layout tests and supported-platform evidence. Technical debt includes limited venue-specific fixtures, absence of independent accounting reconciliation, and incomplete production gateway validation.

