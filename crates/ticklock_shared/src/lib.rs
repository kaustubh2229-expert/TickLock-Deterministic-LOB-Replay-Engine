use serde::{Deserialize, Serialize};
use uuid::Uuid;

pub type Id = Uuid;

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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StrategyRecord {
    pub id: Id,
    pub version: u32,
    pub builtin: bool,
    pub archived: bool,
    pub definition: StrategyDefinition,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DatasetRecord {
    pub id: Id,
    pub name: String,
    pub path: String,
    pub events: u64,
    pub sha256: String,
    pub generated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunRequest {
    pub strategy_id: Id,
    pub dataset_id: Id,
    pub seed: u64,
    pub verify_determinism: bool,
    pub max_events: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Queued,
    Running,
    Completed,
    Failed,
    Cancelled,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RunSummary {
    pub id: Id,
    pub strategy_id: Id,
    pub dataset_id: Id,
    pub strategy_version: u32,
    pub status: RunStatus,
    pub progress: u8,
    pub error: Option<String>,
    pub report: Option<ReplaySummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ReplaySummary {
    pub packets_ingested: u64,
    pub events_decoded: u64,
    pub strategy_actions: u64,
    pub gateway_events: u64,
    pub cancel_rejects: u64,
    pub stale_ioc_misses: u64,
    pub fills: u64,
    pub maker_fills: u64,
    pub taker_fills: u64,
    pub net_position_raw: i64,
    pub net_pnl_raw: i64,
    pub fees_raw: i64,
    pub elapsed_wall_ns: u64,
    pub throughput_events_per_sec: u64,
    pub determinism: Option<DeterminismSummary>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DeterminismSummary {
    pub verified: bool,
    pub book: String,
    pub fills: String,
    pub pnl: String,
    pub events: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ApiError {
    pub error: String,
    pub code: String,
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
