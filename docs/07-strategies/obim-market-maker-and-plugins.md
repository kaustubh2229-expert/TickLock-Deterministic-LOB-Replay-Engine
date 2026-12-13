# Built-in strategies and plugins

OBIM computes top-level imbalance in basis-point-style integer units and applies configurable entry/exit thresholds, spread, position, stop/take, cooldown, order quantity, and passive/IOC exit behavior. The market maker models queue-jumping behavior through `MarketMakerConfig` and matching feedback.

`strategy_abi` defines version 1 `#[repr(C)]` records, `StrategyVTable`, synchronous callbacks for book/trade/fill/timer, and a bounded `IntentRing`. With `dynamic`, `libloading` looks for `strategy_create_v1`; the library remains alive for the vtable lifetime. With `python`, `PythonL2View` exposes caller-owned read-only memory views. Plugins are trusted native code, not sandboxed extensions.

