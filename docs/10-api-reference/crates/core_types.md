# `core_types`

`#![no_std]` foundational types with no external dependencies. Public primitives include `OrderId`, `SymbolId`, `SequenceNum`, `TimestampNs`, `Side`, `OrderAction`, `ExecStatus`, and fixed-point `Price`, `Qty`, `Notional`, and `Pnl`. Scale is `10^8`; raw values are signed `i64`. Checked and saturating operations are available, with widened arithmetic used by callers for notional/P&L. Safety status: safe Rust with `forbid(unsafe_code)`. Tests cover layout, signs, overflow, clock monotonicity, and P&L.

