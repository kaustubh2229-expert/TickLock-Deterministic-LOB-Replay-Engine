# Order book and matching engine

`order_book` owns an arena-backed limit order book with intrusive per-price FIFO links and a fixed-capacity order map. The book exposes best prices, levels, order insertion/cancel/replace, historical event application, invariant checks, and SIMD/scalar VWAP/depth scans. `matching_sim` layers strategy orders, historical depletion, fills, maker/taker fees, iceberg tracking, and policy selection on top.

The microstructure module exposes `PriceTime`, `ProRata`, and `LeadMarketMaker` allocation policies through compile-time generic paths. `indicative_auction` computes an equilibrium-style auction result. Institutional order configuration includes iceberg/reserve, peg, minimum quantity, FOK, IOC, and post-only concepts; exchange-specific behavior should be reviewed against the implementation and tests before relying on it as a venue model.

Existing evidence: `order_book/tests/lob_invariants.rs`, `matching_sim/tests/matching_fidelity.rs`, and `matching_sim/src/microstructure.rs` unit tests. These establish deterministic local behavior, not conformance to every exchange rule.

