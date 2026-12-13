# Feature flags and API status

| Crate | Feature | Effect | Validation |
|---|---|---|---|
| `kernel_bypass` | `offline_pcap` (default) | Offline capture source | Workspace tests |
| `kernel_bypass` | `dpdk` | DPDK FFI/build path | All-features check; real headers/hardware not present on Windows |
| `kernel_bypass` | `ef_vi` | Solarflare FFI/build path | All-features check; real headers/hardware not present on Windows |
| `mem_infra` | `loom` | Loom test dependency/path | Dedicated CI test |
| `sim_runner` | `parquet` | Optional Parquet export dependency | All-features and package check |
| `strategy_abi` | `dynamic` | `libloading` plugin loader | All-features check and ABI tests |
| `strategy_abi` | `python` | PyO3 Python view | All-features check; packaging not exercised here |

No feature enables a dashboard, HTTP server, SQL persistence, or browser runtime.

