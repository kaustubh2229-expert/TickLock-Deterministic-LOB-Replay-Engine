# Execution simulation and result interpretation

Strategy actions pass through latency scheduling, `risk_guard`, and the configured execution sink. `SimulatedExchangeSink` drives the matching simulator; `LiveNicTxSink` is an abstraction over a native TX transport and requires platform-specific integration. Fills are classified maker/taker, fees are fixed-point, and ledger output reports position/P&L.

A positive synthetic P&L is not evidence of live profitability. Interpret fills in the context of queue reconstruction, feed completeness, hidden liquidity, latency calibration, fee schedule, symbol scale, and the counterfactual nature of strategy orders. Compare identical seeds and configs when attributing a change to latency or strategy logic.

