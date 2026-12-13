# Risk, accounting, and financial precision

`risk_guard` checks fixed-point maximum quantity/notional, message-rate and order-to-trade limits, inventory/delta bands, self-trade prevention, and kill-switch state. The runner can model a risk-breach halt and cancellation of active strategy orders. Exact production policy equivalence requires comparing configuration and implementation with the intended live risk system; this repository does not establish that equivalence.

`PositionLedger` tracks fills, maker/taker counts, inventory, fees, realized/unrealized P&L, and mark price using `i128` intermediates before checked/saturating conversion to fixed-point wrappers. Verify unit scale and sign conventions before integrating with an external accounting system. Independent trade-log reconciliation is a documented remaining validation item.

