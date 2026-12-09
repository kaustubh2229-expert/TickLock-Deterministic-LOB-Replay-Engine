# Testing Guide

Run all commands from the workspace root.

## Standard Checks

```powershell
cargo fmt --check
cargo check --workspace
cargo test --workspace --release
```

The release test command is the primary gate because the workspace uses optimized, LTO-enabled profiles and includes zero-allocation and stress tests. Run the full suite after changes to shared types, allocators, queues, parsers, order-book behavior, or replay logic.

## Targeted Tests

Use package-specific commands while iterating:

```powershell
cargo test -p core_types --release
cargo test -p order_book --release --test lob_invariants
cargo test -p packet_ingest --release --test ingest_harness
cargo test -p sim_runner --release --test determinism_and_strategy
```

Tests should describe observable behavior, for example `fifo_priority_mid_queue_cancel_and_crossing_match`. Add unit tests beside implementation code and integration tests under the owning crate's `tests/` directory.

## Benchmarks and Determinism

Run performance checks with:

```powershell
cargo bench -p sim_runner
cargo run -p sim_runner --release -- --verify-determinism --events 1000000
cargo run -p sim_runner --release -- --strategy obim --events 1000000
cargo run -p sim_runner --release -- --strategy obim --verify-determinism --events 1000000
```

OBIM defaults to five levels, 0.35/0.10 entry and exit thresholds, 50-unit
maximum inventory, 5-unit orders, three-tick maximum entry spread, 5/8-tick
stop-loss/take-profit, and a 100,000 ns cooldown. Override them with
`--obim-depth`, `--obim-entry-bps`, `--obim-exit-bps`, `--obim-max-position`,
`--obim-order-qty`, `--obim-max-spread-ticks`, `--obim-stop-loss-ticks`,
`--obim-take-profit-ticks`, `--obim-cooldown-ns`, and
`--obim-exit-policy passive|ioc`.

For constant gateway-latency sweeps, pass `--feed-latency-ns N` and
`--order-latency-ns N`; specifying either flag selects a deterministic constant
profile for that leg. Omitting them preserves the default seeded log-normal
profiles.

The 10-million-event determinism test runs as part of the normal integration-test suite. To run only that test:

```powershell
cargo test -p sim_runner --release --test determinism_and_strategy --exact determinism_10m_events_bit_exact_sha256_zero_heap
```

Record benchmark regressions and platform or hardware assumptions in the change description.
