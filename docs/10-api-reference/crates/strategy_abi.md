# `strategy_abi`

Defines versioned C-layout strategy records, `StrategyVTable`, synchronous callback contracts, `IntentRing`, optional dynamic loading, and optional PyO3 `PythonL2View`. The ABI is only as safe as caller validation and plugin behavior; dynamic libraries are trusted code. No allocator-owned Rust strings or trait objects cross the boundary.

