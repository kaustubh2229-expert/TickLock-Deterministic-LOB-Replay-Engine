# OBIM Implementation

`OrderBookImbalanceMomentum` is implemented in `crates/sim_runner/src/obim.rs` and exported by `sim_runner`.

## Signal

The strategy reads the existing zero-copy `BookSnapshotView` and sums the first five `PriceLevel` quantities on each side. It computes `(bid - ask) / (bid + ask)` in integer basis points using `i128` intermediates. Empty books return no signal; one-sided books return +/-10,000 bps but cannot pass the two-sided spread gate.

## Risk and Lifecycle

`ObimConfig` exposes depth, thresholds, fixed-point order sizing, spread, stop/take levels, cooldown, maximum active entries, and passive/IOC exit policy. Working entry and exit orders track leaves quantity, pending cancels, partial fills, average entry price, and signed inventory without heap allocation. The engine now forwards order results and accepted cancels through defaulted `ExecutionStrategy` callbacks, preserving `MarketMakerQueueJumper` compatibility.

IOC exits use the existing `SubmitMarket`/`TimeInForce::Ioc` path. Passive exits use post-only limits at the opposite top of book. The strategy never reverses intentionally: exit quantity is bounded by current absolute inventory.

## CLI

```powershell
cargo run -p sim_runner --release -- --strategy obim --events 1000000
cargo run -p sim_runner --release -- --strategy obim --verify-determinism --events 1000000
```

OBIM options include `--obim-entry-bps`, `--obim-exit-bps`, `--obim-max-position`, `--obim-order-qty`, `--obim-max-spread-ticks`, `--obim-stop-loss-ticks`, `--obim-take-profit-ticks`, `--obim-cooldown-ns`, and `--obim-exit-policy passive|ioc`.
