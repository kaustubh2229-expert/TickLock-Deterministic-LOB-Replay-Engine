# Deterministic replay, divergence, and results

`verify_bit_exact_determinism` runs the same capture/configuration twice and compares four digests: book state, fills, P&L, and event log. `ticklock diff --run-a FILE --run-b FILE` compares fixed 24-byte records containing timestamp, sequence, and state hash, reporting the first differing record.

Determinism requires identical input bytes, seed, configuration, feature set, native ABI, and relevant platform behavior. It does not make a corrupt capture correct, and it does not make two different venue interpretations equivalent. Reports include event counts, action/fill counts, accounting, latency summaries, allocation counters, and digests.

