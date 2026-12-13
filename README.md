# TickLock Deterministic LOB Replay Engine

TickLock is a headless Rust/C/C++ workspace for replaying packet-captured market data through a deterministic limit-order-book, matching, latency, strategy, risk, accounting, and telemetry pipeline. It is designed for quantitative research and execution-simulation evaluation; it is not a hosted service, exchange certification, or claim of live-trading profitability.

## Scope and problem

Execution research is sensitive to queue position, partial fills, feed/order latency, fixed-point fees, inventory, and event ordering. TickLock keeps those dimensions in an offline reproducible process. A run can be repeated with the same capture bytes, seed, configuration, feature set, and supported toolchain, then compared through book, fill, P&L, and event-log SHA-256 digests.

The intended users are quantitative researchers, market-microstructure engineers, Rust systems engineers, and acquiring teams performing source-code evaluation. The repository does not include exchange entitlements, proprietary historical data, a FIX session service, a browser UI, a database, production credentials, or a live deployment package.

## Architecture

```mermaid
flowchart LR
  C[PCAP / PCAPNG / optional native RX] --> I[packet_ingest]
  I --> P[protocol_codecs]
  P --> B[order_book]
  B --> M[matching_sim]
  M --> G[latency_impact]
  G --> S[sim_runner strategies]
  S --> R[risk_guard]
  R --> X[execution sinks]
  X --> A[accounting and telemetry]
  A --> D[SHA-256 / Parquet / reports]
```

The detailed ownership map is in [`docs/03-architecture/system-architecture.md`](docs/03-architecture/system-architecture.md). Initialization allocates arenas, books, slabs, schedulers, histograms, and SPSC rings before the optional zero-allocation running phase.

## Actual capabilities

| Capability | Repository status |
|---|---|
| Fixed-point prices, quantities, notional, and P&L | Implemented; `10^-8` scale with checked/saturating operations and widened intermediates. |
| L2/L3-style visible order-book reconstruction | Implemented and invariant-tested for supported normalized events. |
| PCAP/PCAPNG capture parsing | Implemented and tested across endian/timestamp variants. |
| ITCH, OUCH, and FAST codec modules | Implemented as codec surfaces; venue/session completeness is not certified. |
| FIFO, pro-rata, LMM, and auction simulation | Implemented deterministic policies; venue-rule parity remains partial. |
| Queue position, partial fills, fees, iceberg behavior | Implemented model paths with matching-fidelity tests. |
| Feed/order latency and seeded jitter | Implemented in `latency_impact`; calibration is user-supplied. |
| Risk gate and kill-switch model | Implemented; equivalence to a live risk service is unverified. |
| Market maker and OBIM strategies | Implemented and exercised by integration tests/CLI. |
| Dynamic strategy ABI and Python memory views | Optional implemented interfaces; packaging and isolation are caller responsibilities. |
| DPDK/ef_vi, huge pages, CPU affinity | Platform-dependent native paths; real hardware was not available in this Windows validation. |
| Parquet telemetry | Optional dependency/feature path; no persistent application state is required. |
| FIX session engine or exchange certification | Not implemented/claimed. |

See [`docs/01-overview/feature-matrix.md`](docs/01-overview/feature-matrix.md) for evidence and boundaries.

## Prerequisites and build

Rust stable with Cargo, `rustfmt`, and `clippy` is required. A C/C++ compiler is required for `cpp_kernels` and native build scripts. Linux DPDK/ef_vi paths additionally require vendor SDKs, headers, drivers, NICs, and privileges. Python and maturin are required only for the optional PyO3 strategy surface.

The validated host used Rust `1.100.1` and `x86_64-pc-windows-msvc`; CPU identity was unavailable in the restricted environment, so benchmark numbers are non-portable.

```powershell
cargo check --workspace --locked
cargo build --workspace --release --locked
cargo run -p sim_runner --bin ticklock --release -- --events 100000
```

Without `--pcap`, `ticklock` generates a temporary synthetic ITCH 5.0 capture, replays it, prints event/fill/accounting counts, latency histograms, allocation counters, and four digests, then removes the temporary file.

## Strategies, latency, and determinism

```powershell
cargo run -p sim_runner --bin ticklock --release -- --strategy market_maker --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --seed 42 --feed-latency-ns 12000 --order-latency-ns 18000 --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --verify-determinism --events 1000000
```

OBIM options are documented in [`docs/10-api-reference/cli-and-configuration.md`](docs/10-api-reference/cli-and-configuration.md). Supplying a latency flag selects a constant profile for that leg; otherwise the default seeded profile is used. Determinism compares Run A and Run B; it does not make the simulated market historical or live-realistic.

## Historical replay

```powershell
cargo run -p sim_runner --bin ticklock --release -- --pcap C:\captures\venue-session.pcap --strategy obim
```

The capture must exist and contain supported UDP/feed framing and message dialect. Record its hash, symbol mapping, timestamp assumptions, and legal redistribution basis. `sample.pcap` is a placeholder path, not a repository fixture.

## Benchmarking and integration

```powershell
cargo run -p sim_runner --bin ticklock --release -- --bench --events 1000000
cargo bench -p sim_runner --release --locked
```

The CLI reports stage p50/p90/p99/p99.9 histograms, throughput, and running-phase allocation counters. Observed Windows synthetic runs ranged from approximately 2.14M to 2.76M events/s with zero running allocations, including completed 100M-event OBIM and market-maker runs. The operator reports approximately 3 GiB RAM and two CPU cores for the 100M tests on an HP OMEN laptop with an Intel Core Ultra 7 14th-generation processor, 16 physical cores, 24 GB DDR5-5600 memory, and NVMe storage. These figures are machine-specific and were not sampled by TickLock’s internal telemetry. See [`docs/09-performance/benchmark-results.md`](docs/09-performance/benchmark-results.md) and the raw [`reports/benchmarks/2026-12-13-user-transcript.md`](reports/benchmarks/2026-12-13-user-transcript.md).

Rust callers use `sim_runner` exports and `ExecutionStrategy`. Native consumers use `strategy_abi` version 1 `StrategyVTable` with synchronous callbacks and caller-owned output buffers. Python can use the optional `PythonL2View`; a complete wheel/maturin distribution is not included. C++ integration is currently the `cpp_kernels` internal ABI boundary.

## Repository map

```text
crates/core_types       fixed-point and timestamp primitives
crates/mem_infra        arena, slab, SPSC, allocator guard
crates/packet_ingest    mmap capture, wire timestamps, sequence recovery
crates/protocol_codecs  ITCH/OUCH/FAST normalization
crates/order_book       visible book and invariants
crates/matching_sim     fills, queues, policies, auctions
crates/latency_impact   seeded latency and impact scheduler
crates/risk_guard       deterministic order gate
crates/sim_runner       replay orchestration, CLI, reports
crates/strategy_abi     C ABI, dynamic loader, Python view
crates/kernel_bypass    offline/native packet paths
crates/cpp_kernels      C++ SIMD/scalar kernels
crates/ticklock_*       reusable strategy/configuration helpers
docs/                   engineering and due-diligence documentation
reports/                existing research reports, not production certification
```

## Validation

```powershell
cargo fmt --all -- --check
cargo check --workspace --locked
cargo build --workspace --release --locked
cargo test --workspace --release --locked
cargo doc --workspace --no-deps --locked
cargo test --workspace --doc --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

For the exact deterministic test, pass the filter to the test harness:

```powershell
cargo test -p sim_runner --release --test determinism_and_strategy --locked -- --exact determinism_10m_events_bit_exact_sha256_zero_heap
```

## Limitations, licensing, and handover

Queue reconstruction cannot recover unobserved hidden orders or missing market data. Impact parameters require calibration. Protocol modules do not establish venue certification. Native networking paths require target hardware. Dynamic plugins are trusted in-process code. The repository contains no proprietary data or exchange entitlements. Independent accounting reconciliation, security review, SBOM generation, and commercial license confirmation remain buyer responsibilities.

The current `LICENSE` is BSL-1.1-style and explicitly restricts commercial use without a separate commercial license. Do not infer that source-code acquisition, trading use, or data redistribution rights are granted by this repository. Begin a technical handover with [`docs/16-technical-due-diligence/buyer-evaluation-guide.md`](docs/16-technical-due-diligence/buyer-evaluation-guide.md) and [`docs/16-technical-due-diligence/acquisition-acceptance-checklist.md`](docs/16-technical-due-diligence/acquisition-acceptance-checklist.md).

