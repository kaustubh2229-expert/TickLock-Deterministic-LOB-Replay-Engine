# TickLock institutional limit-order-book simulator

TickLock is a deterministic, fixed-point Rust workspace for replaying multi-venue market data,
simulating queue-aware execution, and validating strategy behavior against live-wire contracts.
Every timestamp is integer nanoseconds and monetary calculations use `i128` intermediates.

## Architecture

```text
PCAP / DPDK / ef_vi → packet_ingest → time_sync / merge / gap recovery → protocol_codecs
                                      ↓
             order_book → matching_sim (FIFO / pro-rata / LMM / auctions)
                                      ↓
       strategy_abi / PyO3 → risk_guard → ExecutionSink
                                      ↓
       sim_runner → deterministic telemetry / SHA-256 digests / ticklock diff
```

The dependency flow is `core_types` → `mem_infra` → `packet_ingest`, `order_book`, and
`protocol_codecs` → `matching_sim` → `sim_runner`. `strategy_abi` and `risk_guard` are standalone
integration boundaries; `kernel_bypass` and `cpp_kernels` contain optional native paths.

## Feature matrix

| Capability | Default | Optional configuration |
|---|---:|---|
| Offline PCAP/PCAPNG | yes | `kernel_bypass/offline_pcap` |
| AVX-512 / AVX2 dispatch | runtime | x86-64 CPU feature detection |
| ARM64 NEON dispatch | runtime | AArch64 target |
| DPDK RX/TX | no | `kernel_bypass --features dpdk` |
| Solarflare ef_vi | no | `kernel_bypass --features ef_vi` |
| Dynamic strategy plugins | no | `strategy_abi --features dynamic` |
| PyO3 research module | no | `strategy_abi --features python` + maturin |
| Parquet telemetry | no | `sim_runner --features parquet` |
| Loom SPSC permutations | no | `mem_infra --features loom` |
| Huge pages / CPU pinning | best effort | Linux privileges, `ArenaConfig::{huge_page_size,cpu_core}`; 2 MiB or 1 GiB `MAP_HUGETLB` |

## Reproducible verification

```powershell
cargo fmt --all -- --check
cargo test --workspace --locked
cargo run -p sim_runner --bin ticklock --release -- --verify-determinism --events 1000000
cargo run -p sim_runner --bin ticklock -- diff --run-a run-a.ticks --run-b run-b.ticks
```

`ticklock diff` consumes 24-byte little-endian records `(timestamp_ns, sequence_number,
state_hash)` and reports the first divergence. Latency reports must record CPU model, microcode,
kernel, NIC, queue/core pinning, compiler version, and feature set alongside p50/p99/p99.9 ns.
Do not copy benchmark numbers between machines or claim a production SLA from the simulator alone.

## Headless CLI workflows

The primary executable is the offline `ticklock` binary:

```powershell
cargo run -p sim_runner --bin ticklock --release -- --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --verify-determinism --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --verify-determinism --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --bench --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --pcap sample.pcap --strategy obim
```

The same engine is available as Rust libraries. `strategy_abi` provides the stable external
strategy boundary and optional PyO3/maturin research bindings; `sim_runner` exports structured
telemetry and optional Parquet without persistent application state.

## Safety boundaries

Native bypass code is Linux/driver dependent and must be reviewed before privileged setup.
When DPDK or ef_vi headers are unavailable, the optional feature matrix builds against explicit
unavailable-device stubs; those stubs return a deterministic unsupported-device error and never
claim that packets were transmitted. A configured Linux build selects the real zero-copy rings.
External strategy plugins receive only versioned `#[repr(C)]` records and synchronous callbacks;
`strategy_abi::IntentRing` is the bounded SPSC order-intent handoff, while the PyO3
`PythonL2View` exposes read-only memoryviews over caller-owned L2 arrays. Plugins must not retain
borrowed book pointers or call back after the callback returns.
