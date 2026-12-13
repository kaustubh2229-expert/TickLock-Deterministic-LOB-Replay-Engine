# Workspace and dependency graph

```mermaid
graph TD
  core_types --> mem_infra
  core_types --> packet_ingest
  core_types --> protocol_codecs
  core_types --> order_book
  mem_infra --> order_book
  cpp_kernels --> order_book
  packet_ingest --> kernel_bypass
  order_book --> matching_sim
  protocol_codecs --> matching_sim
  matching_sim --> latency_impact
  order_book --> latency_impact
  matching_sim --> sim_runner
  latency_impact --> sim_runner
  kernel_bypass --> sim_runner
  risk_guard --> sim_runner
  ticklock_shared --> ticklock_strategies
  sim_runner --> ticklock_strategies
  strategy_abi -. optional integration .-> sim_runner
```

The root workspace uses resolver 2, Rust 2021, and release LTO with one codegen unit and aborting panic behavior. Optional features are additive and are documented in the root README and [`feature-flags-and-api.md`](../10-api-reference/feature-flags-and-api.md).

