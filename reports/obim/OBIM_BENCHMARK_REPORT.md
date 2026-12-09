# OBIM Benchmark Report

Command:

```powershell
cargo bench -p sim_runner --bench replay_criterion -- --noplot
```

Measured Criterion results on the current Windows host:

| Benchmark | Median |
|---|---:|
| Top-five imbalance | 14.505 ns |
| Existing 100K MM replay | 55.261 ms |
| 100K OBIM replay | 59.340 ms |

The observed midpoint replay difference is approximately +7.4% for this run, but Criterion reported substantial run-to-run variation and performance regressions against its local saved baseline. This is not a controlled comparison against the historical 3.047M events/sec reference.

The 100M OBIM replay stage histograms reported strategy-evaluation p50/p90/p99/p99.9/max of 55/129/193/314/5,338,009 ns and end-to-end 430/892/1,768/2,928/5,340,128 ns. Running-phase allocations and deallocations were both zero. Peak process memory and a separate decision-allocation counter were not instrumented.
