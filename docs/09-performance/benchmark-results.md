# Available benchmark results

These are observed command outputs from this checkout, not portable performance claims. Host CPU identity was not accessible from the restricted Windows environment and therefore is intentionally not reported.

| Run | Events | Strategy | Observed throughput | End-to-end p50 | Running allocs |
|---|---:|---|---:|---:|---:|
| CLI replay | 1,000,000 | default market maker | 2,143,483 events/s | 394 ns in that run | 0 |
| CLI replay | 1,000,000 | OBIM | 2,445,281 events/s | 382 ns in that run | 0 |
| CLI `--bench` | 1,000,000 | default market maker | 2,461,283 events/s | 374 ns in that run | 0 |

The same 1M configuration matched book/fills/P&L/event-log digests in Run A and Run B for both default and OBIM verification. The repository’s 10M deterministic integration test passed in 7.57–8.53 seconds in separate invocations. No 100M run was executed during this documentation pass; no 100K/100M result is claimed here.

Reproduce with the commands in [`benchmark-and-validation.md`](benchmark-and-validation.md). These synthetic results are not live exchange throughput or execution latency.

