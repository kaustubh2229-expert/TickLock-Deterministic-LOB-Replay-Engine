# Performance architecture and benchmark method

The performance design combines preallocated `ArenaMemory`, slab-backed objects, fixed-capacity maps, cache-line alignment, SPSC rings, integer arithmetic, optional AVX/scalar C++ kernels, and an allocator guard. Linux-only options include CPU affinity, huge-page mmap attempts, DPDK, and Solarflare ef_vi. Missing native headers select explicit unavailable-device stubs rather than silently claiming hardware operation.

The runner measures stages with `rdtscp` converted through a calibrated TSC path. Histograms report min/mean/p50/p90/p99/p99.9/max. These measurements are process-local and platform-specific; they are not wire latency or exchange matching latency.

For a defensible benchmark record CPU model, RAM, OS/kernel, Rust/C++ compiler, profile, features, capture hash, event count, seed, pinning, warm-up, repetitions, and whether huge pages/native RX were active. Use `cargo bench -p sim_runner --locked` for Criterion and the CLI `--bench` path for the replay report.

