# Source and crate inventory

The workspace contains 16 crates: foundational `core_types`; memory `mem_infra`; book/matching `order_book` and `matching_sim`; input `packet_ingest`, `protocol_codecs`, and `kernel_bypass`; latency `latency_impact`; orchestration `sim_runner`; risk `risk_guard`; native `cpp_kernels`; ABI `strategy_abi`; configuration/strategy helpers `ticklock_shared` and `ticklock_strategies`; and the small `lob_engine` crate.

Each crate has an API inventory in [`docs/10-api-reference/crates`](../10-api-reference/crates). The removed dashboard/server crates are intentionally absent from the final source inventory.

