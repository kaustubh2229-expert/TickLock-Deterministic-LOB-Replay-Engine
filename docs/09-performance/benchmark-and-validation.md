# Benchmark and validation procedure

Record: commit, `rustc -Vv`, Windows build or Linux kernel, exact CPU model, physical/logical core count, installed RAM, storage, profile, feature set, input capture SHA-256, event count, seed, pinning, huge-page result, warm-up, repetitions, wall-clock boundary, peak working set/private bytes, CPU sampling method, and allocation counters. For the supplied HP OMEN evidence, the operator reported approximately 3 GiB RAM and two CPU cores for 100M-event runs, but did not record the sampling method.

```powershell
cargo bench -p sim_runner --release --locked
cargo run -p sim_runner --bin ticklock --release -- --bench --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --bench --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --verify-determinism --events 1000000
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --verify-determinism --events 1000000
```

Use release builds, warm the process where appropriate, repeat enough times to report variability, and separate initialization from the guarded running phase. Do not compare measurements from different CPUs or native feature sets without preserving those dimensions.

