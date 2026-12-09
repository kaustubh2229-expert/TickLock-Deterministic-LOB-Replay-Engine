# OBIM Validation Report

Validation date: 2026-12-09. Platform: Windows x86_64 MSVC. Data: deterministic synthetic ITCH/PCAP; no historical PCAP was available.

## Workloads

| Workload | Result | Observed |
|---|---|---:|
| Smoke replay | PASS | 1,000 events |
| Functional replay | PASS | 10,000 events |
| Small replay | PASS | 100,000 events; 9 actions, 10 fills |
| 1M replay | PASS | 1,000,000 events; 119 actions, 102 fills |
| 1M determinism | PASS | all four SHA-256 digests matched |
| Large replay | PASS | 10,000,000 events; 1,016 actions, 980 fills |
| Extended stress | PASS | 100,000,000 events; 10,102 actions, 9,845 fills |

All replays reported zero heap allocations and zero deallocations during `SimPhase::Running`.

## Correctness Coverage

Unit tests cover the required +0.50/-0.50/0.00/empty signal cases, exact entry threshold, five-level aggregation path, spread rejection, working-order limit, partial fills, passive exits, IOC exits, and no-reversal behavior. Existing workspace tests cover FIFO priority, queue depletion, cancel/fill races, parser integrity, and ledger accounting.

Clippy remains incomplete because the pre-existing `mem_infra` `clippy::mut_from_ref` deny fails workspace linting. The repository-wide format check also reports pre-existing formatting drift in untouched extracted files.

Historical PCAP validation: NOT EXECUTED.
