# `risk_guard`

`RiskGuard` is a fixed-capacity, zero-allocation order gate. It validates size/notional, message rate, OTR, inventory, self-trade prevention, and kill-switch state using fixed-point values. It returns explicit decisions and supports release of completed-fill/STP state. Unit tests cover configured limits and kill-switch behavior. Policy equivalence to a live risk service is not established.

