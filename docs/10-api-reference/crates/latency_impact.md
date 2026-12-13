# `latency_impact`

Contains seeded latency profiles, integer PRNG, fixed scheduler, dual-leg gateway, stale/cancel outcomes, and impact snapshots. Public construction is arena-backed and capacity-bounded. Timestamps are nanoseconds; sigma/configuration units are documented in source types. Tests cover deterministic seeds, FIFO equal timestamps, stale quote behavior, cancel rejects, and impact decay.

