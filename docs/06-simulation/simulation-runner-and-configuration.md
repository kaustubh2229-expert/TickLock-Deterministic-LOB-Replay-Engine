# Simulation runner and configuration

`sim_runner::ReplayConfig` is the library configuration boundary. It controls symbol, capacity limits, seeded latency, histogram recording, zero-allocation enforcement, optional CPU pinning/huge pages, risk limits, and kill-switch behavior. `run_pcap_replay` returns `ReplayReport`; it does not write a database or require a service.

The CLI exposes a subset of this configuration: `--events`, `--pcap`, `--seed`, `--strategy`, `--verify-determinism`, `--bench`, `--pin-core`, feed/order latency flags, and OBIM parameters. The CLI parser is intentionally small and currently uses panics for malformed numeric input.

