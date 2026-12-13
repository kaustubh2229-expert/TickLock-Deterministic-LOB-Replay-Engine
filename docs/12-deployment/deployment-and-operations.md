# Deployment and operations

The supported deployment is an offline executable/library on a controlled workstation or Linux host. Package the binary, matching feature set, capture manifest, configuration, and report schema together. Pin the Rust/C++ toolchain and record native headers/driver versions for hardware paths.

Operational checks should verify input hashes, expected symbol/scale, capacity sizing, seed, latency parameters, allocator counters, digest outputs, and report completeness. There is no service supervisor, authentication layer, database migration, or dashboard operational runbook in the headless repository.

