# Repository Guidelines

## Project Structure & Module Organization

This is a Cargo workspace containing low-latency limit-order-book simulation crates under `crates/`:

- `core_types`, `mem_infra`, and `order_book` provide fixed-point types, arenas/SPSC queues, and book state.
- `protocol_codecs`, `packet_ingest`, and `kernel_bypass` handle wire formats, capture ingestion, and native I/O paths.
- `matching_sim`, `latency_impact`, `lob_engine`, and `sim_runner` implement matching, market impact, orchestration, and replay.
- `cpp_kernels` contains the C++ ABI/native kernels and platform stubs.

Unit code belongs in each crate's `src/`; integration tests are in `crates/*/tests/`; the replay benchmark is in `crates/sim_runner/benches/`.

## Build, Test, and Development Commands

Run commands from the repository root:

```powershell
cargo build --workspace --release
cargo test --workspace --release
cargo bench -p sim_runner
cargo run -p sim_runner --release -- --verify-determinism --events 1000000
```

Use `cargo fmt --check` before submitting changes. Release and benchmark profiles enable optimization and LTO, so use them when validating performance or zero-allocation behavior.

## Coding Style & Naming Conventions

Use Rust 2021 style and `rustfmt` defaults: four-space indentation, `snake_case` functions/modules, `PascalCase` types, and `SCREAMING_SNAKE_CASE` constants. Keep hot-path code allocation-free and preserve fixed-point arithmetic; avoid introducing floating-point operations into core matching paths. Isolate `unsafe` code and document its safety invariants. Keep C/C++ ABI layouts synchronized with Rust `repr(C)` types.

## Testing Guidelines

Add focused unit tests beside implementation code and integration tests under the relevant crate's `tests/`. Name tests by behavior, such as `fifo_priority_mid_queue_cancel_and_crossing_match`. Run the full workspace release suite before handoff; include the relevant package benchmark when changing performance-sensitive code. Tests involving global allocation guards or shared counters must remain deterministic under Cargo's parallel test execution.

## Commit & Pull Request Guidelines

No Git history is available in this checkout to infer an established commit convention. Use short, imperative subjects (for example, `Fix replay benchmark frame layout`) and keep unrelated changes separate. Pull requests should describe behavior changes, list verification commands and results, call out platform or hardware requirements, and include benchmark deltas when performance-sensitive code changes. Do not commit generated `target/` artifacts or local capture files.

## Security & Configuration Notes

Hardware bypass paths and hugepage setup are Linux-specific; review `crates/kernel_bypass/scripts/` before running privileged setup. Treat packet captures and native FFI inputs as untrusted, and preserve bounds checks at parsing boundaries.
