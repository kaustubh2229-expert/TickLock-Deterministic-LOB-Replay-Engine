# Product and capability overview

TickLock is a Rust workspace for deterministic replay of packet-captured market data into an in-memory limit-order-book, matching simulator, latency model, strategy, risk, accounting, and telemetry pipeline. The primary executable is the offline `ticklock` binary in `sim_runner`.

## Intended users

- Quantitative researchers testing execution-sensitive hypotheses.
- Trading-system engineers validating order-book and queue behavior.
- Infrastructure engineers measuring deterministic replay throughput and tail latency.
- Acquiring teams evaluating source ownership, integration boundaries, and remaining engineering work.

## Scope

Implemented scope includes synthetic ITCH 5.0 PCAP generation, PCAP/PCAPNG ingestion primitives, normalized protocol events, fixed-point books and matching, FIFO/pro-rata/LMM/auction policies, latency and impact models, built-in market-maker and OBIM strategies, risk checks, SHA-256 replay verification, optional Parquet output, a C-compatible strategy ABI, and optional Python memory views.

The repository does not include exchange entitlements, proprietary historical data, a live trading certification, a hosted service, a browser UI, or a guarantee that a simulated fill is achievable in production.

## Maturity language

- **Implemented:** present in source and exercised by tests or CLI paths.
- **Validated:** an explicit repository command passed on the recorded platform.
- **Platform-dependent:** source exists but needs OS, headers, driver, NIC, or privilege support.
- **Partial:** an abstraction or codec exists, but exchange-specific behavior or production integration is incomplete.
- **Unverified:** no evidence in this checkout supports a stronger claim.

