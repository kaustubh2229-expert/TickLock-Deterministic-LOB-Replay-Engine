# C ABI and Python reference

`strategy_abi` exports stable layout declarations rather than a Rust trait object. `STRATEGY_ABI_VERSION` is `1`; `BookView`, `L2Level`, `OrderIntent`, `FillEvent`, `StrategyVTable`, and `EmitFn` use `#[repr(C)]` where applicable. A plugin exports `strategy_create_v1` returning a vtable. Callbacks must be synchronous, must honor pointer/length validity, and must not retain borrowed views.

The Python feature wraps caller-owned `L2Level` arrays as read-only memory views. The caller owns the arrays and must keep them alive while Python retains the view. This is a zero-copy view boundary, not a complete Python strategy runner or wheel distribution.

