# Integration and research workflows

Rust callers should use `sim_runner` exports and pass a deterministic `ReplayConfig` plus an `ExecutionStrategy`. Native strategy consumers use `strategy_abi` with the versioned vtable and caller-owned output slices. Python consumers use the optional PyO3 memory view but must maintain array lifetimes. C++ integration is currently through the `cpp_kernels` build/ABI boundary, not a documented standalone C++ simulator API.

Research workflows should preserve input capture hashes, strategy definition, seed, latency/risk configuration, output digest, and allocation counters. Optional Parquet output is a result-export path; the removed dashboard and database are not prerequisites.

