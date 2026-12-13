# Build and quickstart

## Prerequisites

Rust stable with Cargo, `rustfmt`, and `clippy` is required. A C/C++ compiler is required for `cpp_kernels`; Linux native bypass features additionally require the relevant DPDK or Solarflare headers and libraries. Python and maturin are required only for the optional Python strategy surface.

## Build

```powershell
cargo check --workspace --locked
cargo build --workspace --release --locked
```

## Five-minute replay

```powershell
cargo run -p sim_runner --bin ticklock --release -- --events 100000
```

With no `--pcap`, the CLI generates a temporary synthetic ITCH 5.0 PCAP, replays it, prints event/fill/accounting statistics, stage histograms, and four digests, then removes the temporary file.

## Strategy and determinism

```powershell
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --events 100000
cargo run -p sim_runner --bin ticklock --release -- --verify-determinism --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --verify-determinism --events 1000000
```

`--verify-determinism` defaults to ten million events when `--events` is omitted. The CLI currently uses hand-written argument parsing; unknown flags are ignored, while malformed values panic with a diagnostic.

