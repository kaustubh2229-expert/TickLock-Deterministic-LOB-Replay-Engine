# `matching_sim`

`MatchingSimulator` consumes an arena-backed book and normalized historical events, tracks strategy orders, fills, fees, queue estimates, iceberg replenishment, and order semantics. Public policy types include `PriceTime`, `ProRata`, `LeadMarketMaker`, `AllocationPolicy`, `InstitutionalOrderType`, `TimeInForce`, `SimConfig`, `StrategyFill`, and `OrderSubmitOutcome`. Tests cover policy determinism, fees, partial fills, icebergs, auctions, and stress replay.

