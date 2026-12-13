# Available benchmark results

These are observed command outputs supplied from Windows PowerShell runs of this repository, not portable performance claims. The operator has additionally identified the test machine as an HP OMEN Gaming Laptop with an Intel Core Ultra 7 14th-generation processor, 16 physical cores, 24 GB DDR5-5600 memory, NVMe PCIe storage, and Windows. The raw command/output transcript is preserved in [`reports/benchmarks/2026-12-13-user-transcript.md`](../../reports/benchmarks/2026-12-13-user-transcript.md).

The operator reports that the 100M-event tests used approximately 3 GiB of RAM and two CPU cores. These are host-observed resource figures, not measurements emitted by TickLock’s internal telemetry; peak-versus-working-set methodology, Windows build, exact CPU SKU, background load, and sampling interval were not recorded.

| Run | Events | Strategy | Observed throughput | End-to-end p50 | Running allocs |
|---|---:|---|---:|---:|---:|
| CLI replay | 1,000,000 | default market maker | 2,143,483 events/s | 394 ns in that run | 0 |
| CLI replay | 1,000,000 | OBIM | 2,445,281 events/s | 382 ns in that run | 0 |
| CLI `--bench` | 1,000,000 | default market maker | 2,461,283 events/s | 374 ns in that run | 0 |
| User run | 1,000,000 | OBIM; feed 50,000 ns; order 100,000 ns | 2,674,225 events/s | 366 ns | 0 |
| User run | 1,000,000 | OBIM; explicit IOC parameters | 2,668,769 events/s | 370 ns | 0 |
| User run | 100,000,000 | OBIM; default latency configuration | 2,756,769 events/s | 366 ns | 0 |
| User run | 100,000,000 | default market maker; default latency configuration | 2,683,358 events/s | 362 ns | 0 |

The user’s 100M runs completed with zero running allocations. The OBIM 100M run reported 100,000,000 decoded events, 10,097 gateway events, 9,858 fills, p99.9 end-to-end latency of 1,640 ns, and digest values recorded in the raw transcript. The default 100M run reported 100,000,000 decoded events, 1,387,312 gateway events, 2,202,737 fills, p99.9 end-to-end latency of 1,784 ns, and its own digest values. These are synthetic ITCH-generated captures, not historical or live-market evidence.

The transcript also shows compiler warnings for an older source state (`DepletionEvent::exec_qty`, `FlatU64Map::capacity`, and a mutable scheduler index). The current source removes those unused fields/mutability and passes `cargo clippy --workspace --all-targets --locked -- -D warnings`; the transcript warnings remain part of the provenance record and are not reclassified as clean-run evidence.

The same 1M configuration previously matched book/fills/P&L/event-log digests in Run A and Run B for both default and OBIM verification. The repository’s 10M deterministic integration test passed in 7.57–8.53 seconds in separate invocations.

Reproduce with the commands in [`benchmark-and-validation.md`](benchmark-and-validation.md). These synthetic results are not live exchange throughput or execution latency.

