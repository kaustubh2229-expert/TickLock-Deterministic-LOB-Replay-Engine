# Strategy development and integration

The Rust strategy boundary is `sim_runner::ExecutionStrategy`. The runner supplies a read-only `BookSnapshotView`, normalized event context, and a fixed-capacity `SpscProducer<StrategyAction, N>`. Implementations emit typed actions; the runner maps them to order intents, applies risk and latency, and consumes fills/timers through the strategy lifecycle.

Built-ins are `MarketMakerQueueJumper` and `OrderBookImbalanceMomentum`. `ticklock_strategies` builds these from serializable `ticklock_shared::StrategyDefinition` values and retains a declarative strategy path. Use the crate tests and public types as the compatibility reference; no semantic versioning guarantee is declared by version `0.1.0`.

