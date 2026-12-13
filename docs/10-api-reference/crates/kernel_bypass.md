# `kernel_bypass`

Provides `PacketSource` adapters, offline mmap source, `BypassIngestRunner`, TSC calibration, session state, CPU/NUMA helpers, and optional DPDK/ef_vi FFI. `dpdk` and `ef_vi` are compile-time feature paths with unavailable-device stubs when headers are absent. Real descriptor rings, drivers, NICs, and privileges are external requirements. Tests validate offline dispatch, calibration, session sequencing, and platform fallback.

