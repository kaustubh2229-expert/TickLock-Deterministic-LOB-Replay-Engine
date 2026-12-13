# Memory, queues, SIMD, and kernel bypass

`mem_infra` provides arena allocation, slabs, SPSC queues, and allocation-phase tracking. `cpp_kernels` builds the C++ ABI and runtime dispatch/scalar fallback for depth/VWAP kernels. `kernel_bypass` owns capture source adapters, TSC calibration, session state, CPU/NUMA helpers, and optional DPDK/ef_vi FFI.

The zero-allocation claim applies to instrumented initialized replay paths under the allocator guard. It does not include initialization, teardown, OS page faults, dynamic loader work, Python runtime behavior, or arbitrary plugin code. Native TX/RX code requires independent review of descriptor ownership, driver contracts, and NIC configuration.

