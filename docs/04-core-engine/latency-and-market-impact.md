# Latency and market impact

`latency_impact` provides integer fixed-point latency profiles, a seeded pseudo-random generator, an arena-backed event scheduler, a dual feed/order latency gateway, stale-quote and cancel-reject outcomes, and an Almgren–Chriss-inspired impact model. `ReplayConfig` defaults to stochastic log-normal-like feed and order profiles; setting either latency sigma to zero selects a constant profile for that leg.

The model schedules delivery timestamps and applies deterministic sequence tie-breaks. It does not measure a real exchange’s wire-to-match latency and does not prove a particular venue’s impact response. Parameter calibration is an operator responsibility.

