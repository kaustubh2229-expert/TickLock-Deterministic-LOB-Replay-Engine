# Third-party notices

## Dependency inventory scope

The complete resolved dependency graph is in `Cargo.lock`. Direct dependency declarations are in the workspace and crate manifests. The most material direct dependencies are:

| Dependency | Used by | Purpose | Review status |
|---|---|---|---|
| `serde`, `serde_json` | `ticklock_shared`, `ticklock_strategies` | Strategy/config serialization | License metadata should be checked from the resolved registry source before redistribution. |
| `cc` | `cpp_kernels`, `kernel_bypass` | Native build integration | Build-time dependency; native compiler/toolchain required. |
| `libc` | Unix `packet_ingest`, `mem_infra`, `kernel_bypass` | mmap, affinity, OS interfaces | Platform-specific. |
| `loom` | `mem_infra` optional feature | Concurrency model checking | Test-only feature path. |
| `parquet` | `sim_runner` optional feature | Columnar telemetry export | Optional runtime/build feature. |
| `criterion` | `sim_runner` dev dependency | Benchmarks | Development-only. |
| `libloading` | `strategy_abi` optional feature | Dynamic strategy loading | Trusted native plugin boundary. |
| `pyo3` | `strategy_abi` optional feature | Python bridge | Python ABI and maturin packaging are external integration requirements. |

This file is not a legal SPDX inventory. A commercial handover must generate and review a version-pinned SBOM and each resolved package license from the registry metadata. See [`docs/16-technical-due-diligence/software-bill-of-materials.md`](docs/16-technical-due-diligence/software-bill-of-materials.md).

