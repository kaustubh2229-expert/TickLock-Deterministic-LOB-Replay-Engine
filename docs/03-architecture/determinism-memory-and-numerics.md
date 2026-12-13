# Determinism, memory, and numerics

All core financial values use signed fixed-point wrappers with `10^-8` scaling. `Price`, `Qty`, `Notional`, and `Pnl` use checked or saturating operations; widened `i128` intermediates are used for notional/P&L calculations.

Determinism is enforced by explicit sequence/timestamp ordering, fixed-capacity structures, seeded latency PRNGs, deterministic tie-breaks, stable strategy action order, and four SHA-256 streams. It is a property of a fixed binary, feature set, input capture, seed, configuration, and supported platform—not a guarantee across arbitrary compiler, CPU, native-library, or undefined-input changes.

Arena, slab, and SPSC storage are initialized before replay. `SimPhase::Running` can reject heap allocation/deallocation activity in the owning thread. This catches hot-path regressions but does not prove absence of all OS, driver, cache, or external-library work.

