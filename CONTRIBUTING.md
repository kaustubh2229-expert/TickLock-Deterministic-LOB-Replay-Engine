# Contributing and engineering workflow

## Scope

Changes must preserve deterministic event ordering, fixed-point accounting, zero-allocation running phases, and the documented feature boundaries. Do not add a server or browser dependency to the headless engine.

## Local gates

Run from the workspace root:

```powershell
cargo fmt --all -- --check
cargo check --workspace --locked
cargo build --workspace --release --locked
cargo test --workspace --release --locked
cargo doc --workspace --no-deps --locked
cargo test --workspace --doc --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
```

Use `cargo metadata --format-version 1` without `--locked` only when intentionally updating the lockfile after a manifest change. Review the resulting lockfile diff.

## Change expectations

Add focused tests beside the owning crate, document public API changes, record platform assumptions, and include measured benchmark output for performance-sensitive changes. Never weaken determinism, financial, allocator, or invariant assertions to make a gate pass.

