# Benchmark evidence: user-supplied Windows transcript

## Provenance

This file records benchmark values supplied in a PowerShell transcript on 2026-12-13. The operator identifies the host as an HP OMEN Gaming Laptop with an Intel Core Ultra 7 14th-generation processor, 16 physical cores, 24 GB DDR5 at 5600 MT/s, NVMe PCIe storage, and Windows. The transcript did not include the exact CPU SKU, Windows build, Rust version, commit hash, capture hash, or resource-sampling method. It therefore proves that the commands completed in that environment, but it is not a fully reproducible hardware benchmark record.

The operator reports approximately 3 GiB RAM usage and two CPU cores during the 100M-event tests. Treat these as observed host-level estimates; the transcript does not establish whether RAM means peak working set, private bytes, or total process footprint, nor how CPU usage was sampled.

## 1M OBIM with explicit latency

Command:

```powershell
cargo run -p sim_runner --bin ticklock --release -- --strategy obim --events 1000000 --feed-latency-ns 50000 --order-latency-ns 100000
```

Observed:

```text
events=1,000,000; packets=40,000; throughput=2,674,225 events/sec
actions=142; gateway_events=142; cancel_rejects=34; stale_misses=0
fills=109; maker=109; taker=0; position=0.0000; net_pnl=9.2577; fees=-10.0077
running_allocs=0; running_deallocs=0
end_to_end: p50=366 ns; p90=532 ns; p99=812 ns; p99.9=1,496 ns; max=516,382 ns
```

Digests: book `1673fd4b801946cb76297417705634db5650dab3d8bb9ba3196b20b6db57dd55`; fills `b2725de4fbd4f5d740310cfa79250ad9996470dfd6152ce1288c6aec62c58a67`; P&L `cbab4db90424af148db6356d0823b43689141d1636118c4dbdafd1d6a373d0ee`; event log `496dae981440e168411884f5b8b487adbc2388b6dde17bc619e454cf4e869381`.

## 1M OBIM with explicit IOC configuration

The transcript repeated the same command with depth 5, entry 3500, exit 1000, max position 50, quantity 5, stop loss 5, take profit 8, and `--obim-exit-policy ioc`.

Observed: 2,668,769 events/sec; 119 actions; 119 gateway events; 9 cancel rejects; 100 fills (51 maker, 49 taker); zero running allocations; end-to-end p50/p90/p99/p99.9 of 370/524/940/1,672 ns.

Digests: book `1673fd4b801946cb76297417705634db5650dab3d8bb9ba3196b20b6db57dd55`; fills `63ae1a8162cecede358f4736874cf4485362b491c551310a75071a319af9b8e7`; P&L `800d107c747f0e189a958abfb6db6fedd4bef4ab6578ef679e07e7c6d761df1a`; event log `d2383bad26f69ed8f624bb02c013b5c3fc40e07c4932e309eb283c184898800a`.

## 100M runs

The transcript shows two completed 100M synthetic runs:

| Strategy | Throughput | Fills | End-to-end p50/p90/p99/p99.9 | Running allocations |
|---|---:|---:|---:|---:|
| OBIM | 2,756,769 events/sec | 9,858 | 366/466/788/1,640 ns | 0/0 |
| Default market maker | 2,683,358 events/sec | 2,202,737 | 362/524/1,012/1,784 ns | 0/0 |

The transcript reports 4,000,000 packets and 100,000,000 decoded events for each run. Synthetic capture generation and replay completed locally; no historical-feed or live-NIC conclusion follows.

## Warnings in the captured transcript

The transcript printed warnings for unused `exec_qty` and `capacity` fields and an unnecessary mutable scheduler index. Those warnings correspond to an earlier source state. The current repository removes those items and the strict workspace clippy gate passes. The warnings are retained here for auditability rather than silently edited out.

