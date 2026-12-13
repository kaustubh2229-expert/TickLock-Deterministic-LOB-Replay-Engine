# Security architecture and technical risk register

| Severity | Area | Evidence | Impact | Mitigation / remaining risk |
|---|---|---|---|---|
| High | Dynamic plugin loading | `strategy_abi/dynamic` uses `libloading` | Arbitrary plugin code executes in-process | Load only trusted, hashed artifacts; no sandbox is provided. |
| High | Native FFI | `cpp_kernels`, DPDK, ef_vi | Memory-safety/driver faults can crash or corrupt process | Review C/C++ and vendor contracts; run platform-specific sanitizers. |
| Medium | Untrusted PCAP | mmap/parser/codec inputs | Malformed or huge captures can exhaust mapped memory/capacity | Bound capacities, validate lengths, isolate replay process. |
| Medium | Panic/abort | CLI `expect`, release `panic=abort` | Bad inputs terminate the process | Validate wrapper inputs before invocation; improve library error propagation if service embedding is required. |
| Medium | License/data rights | BSL-1.1 and external captures | Commercial use or data redistribution may be unauthorized | Obtain commercial license and dataset entitlements separately. |
| Low | Dependency drift | Cargo.lock and registry dependencies | Supply-chain or advisory exposure | Run `cargo audit`/license tooling in the buyer environment; review lock updates. |

No security audit, penetration test, formal verification, or regulatory assessment is claimed.

