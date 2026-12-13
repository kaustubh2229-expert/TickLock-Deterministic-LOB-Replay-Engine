use serde::{Deserialize, Serialize};
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StrategyDefinition {
    pub name: String,
    pub description: String,
    pub kind: StrategyKind,
    pub parameters: serde_json::Value,
    pub risk: RiskLimits,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum StrategyKind {
    Obim,
    MarketMaker,
    Declarative,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RiskLimits {
    pub max_position: i64,
    pub max_order_qty: i64,
    pub cooldown_ns: u64,
}

impl StrategyDefinition {
    pub fn obim_defaults() -> Self {
        Self {
            name: "OBIM: Order Book Imbalance Momentum".into(),
            description: "Fixed-point top-N order-book imbalance momentum.".into(),
            kind: StrategyKind::Obim,
            parameters: serde_json::json!({"depth":5,"entry_imbalance_bps":3500,"exit_imbalance_bps":1000,"order_qty":5,"max_spread_ticks":3,"stop_loss_ticks":5,"take_profit_ticks":8,"exit_policy":"passive"}),
            risk: RiskLimits {
                max_position: 50,
                max_order_qty: 5,
                cooldown_ns: 100_000,
            },
        }
    }
}
