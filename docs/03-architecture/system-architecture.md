# System architecture

## Processing pipeline

```mermaid
flowchart LR
  C[PCAP / PCAPNG / native RX] --> I[packet_ingest]
  I --> T[time_sync and sequence state]
  T --> P[protocol_codecs]
  P --> B[order_book]
  B --> M[matching_sim]
  M --> L[latency_impact]
  L --> S[sim_runner strategy]
  S --> R[risk_guard]
  R --> X[simulated or native execution sink]
  X --> A[accounting and telemetry]
  A --> D[SHA-256 / reports / Parquet]
```

Initialization allocates the mmap capture, arena-backed books, matching state, scheduler, histograms, and SPSC rings. The replay loop then enters the optional allocator-guarded running phase. Packet descriptors move through fixed-capacity rings; decoded events update the historical book; strategy actions are latency-scheduled, risk checked, and submitted to the simulated execution path.

## Crate ownership

See [`workspace-and-dependency-graph.md`](workspace-and-dependency-graph.md) and the crate API pages. `lob_engine` is currently a small core-types-facing crate, not the owner of the full runner pipeline.

