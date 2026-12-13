# `sim_runner`

The main integration crate. Public exports include `ReplayConfig`, `ReplayReport`, `run_pcap_replay`, `verify_bit_exact_determinism`, `PositionLedger`, latency summaries, strategy traits/actions, sinks, OBIM/market-maker types, synthetic PCAP generation, SHA-256, and diff records. The `ticklock` binary is the supported CLI. The `parquet` feature is optional. Integration tests include 200K and 10M deterministic zero-allocation runs.

