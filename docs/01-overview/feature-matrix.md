# Feature matrix

| Area | Status | Evidence / boundary |
|---|---|---|
| Deterministic synthetic replay | Implemented and validated | `sim_runner` integration tests and 1M/10M CLI runs. |
| PCAP and PCAPNG parsing | Implemented and validated | `packet_ingest/tests/ingest_harness.rs`. |
| ITCH codec | Implemented for the normalized messages used by the runner | `protocol_codecs/src/itch.rs`; exchange dialect coverage is not certification. |
| OUCH codec | Implemented as protocol structures/conversion | `protocol_codecs/src/ouch.rs`; live venue interoperability is unverified. |
| FAST codec | Implemented as parser/normalizer support | `protocol_codecs/src/fast.rs`; fixture and venue coverage is limited. |
| FIX | Not implemented as a FIX session engine | Do not advertise FIX connectivity. |
| FIFO matching | Implemented and tested | `order_book`, `matching_sim`. |
| Pro-rata/LMM/auction policies | Implemented as deterministic simulation policies | `matching_sim/src/microstructure.rs`; venue-rule completeness is partial. |
| Dynamic strategy libraries | Optional implemented ABI loader | `strategy_abi --features dynamic`; plugin trust and ABI compatibility remain caller obligations. |
| Python bridge | Optional implemented memory-view surface | `strategy_abi --features python`; packaging and Python workflow are not a hosted product. |
| DPDK/ef_vi | Platform-dependent native paths and stubs | Linux headers, drivers, NICs, and privileges required. |
| Parquet | Optional implemented export | `sim_runner --features parquet`; no dashboard persistence. |
| Live trading | Not validated | Gateway abstractions do not establish production exchange readiness. |

