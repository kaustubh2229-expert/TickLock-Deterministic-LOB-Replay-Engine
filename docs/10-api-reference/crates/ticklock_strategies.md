# `ticklock_strategies`

Builds `ConcreteStrategy` values from `ticklock_shared::StrategyDefinition`, including OBIM, market maker, and declarative strategies. It depends on the engine crates and is reusable from Rust. Validation is focused on definition parsing/build behavior; external strategy semantics should be tested through `sim_runner` integration tests.

