# Implementation maturity

| Maturity | Areas |
|---|---|
| Implemented and repeatedly tested | Fixed-point core, arena/slab/SPSC, order-book invariants, matching fidelity, offline PCAP/PCAPNG ingestion, synthetic ITCH replay, risk unit checks, digest comparison. |
| Implemented but integration-dependent | Dynamic strategy ABI, PyO3 view, Parquet, DPDK/ef_vi, huge pages, CPU affinity, native TX abstractions. |
| Partial / model-dependent | Venue-specific FAST/OUCH semantics, hidden liquidity and queue reconstruction, auction rule parity, impact calibration, independent accounting reconciliation. |
| Not supplied | FIX session engine, exchange certification, proprietary data, hosted service, production incident evidence, security certification. |

