use core_types::{Qty, Side, TimestampNs};
use matching_sim::{OrderSubmitOutcome, StrategyFill, StrategyOrderId, TimeInForce};
use mem_infra::SpscProducer;
use protocol_codecs::NormalizedEvent;
use sim_runner::{
    BookSnapshotView, ExecutionStrategy, ObimConfig, ObimExitPolicy, OrderBookImbalanceMomentum,
    StrategyAction,
};
use ticklock_shared::{StrategyDefinition, StrategyKind};

pub enum ConcreteStrategy {
    Obim(OrderBookImbalanceMomentum),
    MarketMaker(sim_runner::MarketMakerQueueJumper),
    Declarative(DeclarativeStrategy),
}

pub fn validate(def: &StrategyDefinition) -> Result<(), String> {
    if def.name.trim().is_empty() {
        return Err("strategy name cannot be empty".into());
    }
    if def.risk.max_position <= 0 || def.risk.max_order_qty <= 0 {
        return Err("risk limits must be positive".into());
    }
    match def.kind {
        StrategyKind::Obim => {
            let p = &def.parameters;
            let depth = p.get("depth").and_then(|v| v.as_u64()).unwrap_or(0);
            if !(1..=32).contains(&depth) {
                return Err("OBIM depth must be between 1 and 32".into());
            }
        }
        StrategyKind::MarketMaker => {}
        StrategyKind::Declarative => {
            DeclarativeStrategy::from_definition(def)?;
        }
    }
    Ok(())
}

pub fn build(def: &StrategyDefinition) -> Result<ConcreteStrategy, String> {
    validate(def)?;
    Ok(match def.kind {
        StrategyKind::Obim => ConcreteStrategy::Obim(obim(def)?),
        StrategyKind::MarketMaker => ConcreteStrategy::MarketMaker(
            sim_runner::MarketMakerQueueJumper::new(Default::default()),
        ),
        StrategyKind::Declarative => {
            ConcreteStrategy::Declarative(DeclarativeStrategy::from_definition(def)?)
        }
    })
}

fn obim(def: &StrategyDefinition) -> Result<OrderBookImbalanceMomentum, String> {
    let p = &def.parameters;
    let order_qty = Qty::from_whole(p.get("order_qty").and_then(|v| v.as_i64()).unwrap_or(5))
        .ok_or_else(|| "order_qty overflow".to_string())?;
    let max_abs_position = Qty::from_whole(def.risk.max_position)
        .ok_or_else(|| "max_position overflow".to_string())?;
    let c = ObimConfig {
        depth_levels: p.get("depth").and_then(|v| v.as_u64()).unwrap_or(5) as usize,
        entry_threshold_bps: p
            .get("entry_imbalance_bps")
            .and_then(|v| v.as_i64())
            .unwrap_or(3500) as i32,
        exit_threshold_bps: p
            .get("exit_imbalance_bps")
            .and_then(|v| v.as_i64())
            .unwrap_or(1000) as i32,
        order_qty,
        max_abs_position,
        max_entry_spread_ticks: p
            .get("max_spread_ticks")
            .and_then(|v| v.as_i64())
            .unwrap_or(3),
        stop_loss_ticks: p
            .get("stop_loss_ticks")
            .and_then(|v| v.as_i64())
            .unwrap_or(5),
        take_profit_ticks: p
            .get("take_profit_ticks")
            .and_then(|v| v.as_i64())
            .unwrap_or(8),
        cooldown_ns: def.risk.cooldown_ns,
        exit_policy: if p.get("exit_policy").and_then(|v| v.as_str()) == Some("ioc") {
            ObimExitPolicy::Ioc
        } else {
            ObimExitPolicy::PassiveLimit
        },
        ..ObimConfig::default()
    };
    Ok(OrderBookImbalanceMomentum::new(c))
}

#[derive(Clone, Copy)]
enum Condition {
    Imbalance { bps: i32 },
    Spread { ticks: u32 },
    PositionPositive,
    PositionNegative,
    Always,
}
#[derive(Clone, Copy)]
enum Action {
    Long,
    Short,
    Flatten,
    None,
}

pub struct DeclarativeStrategy {
    condition: Condition,
    action: Action,
    qty: Qty,
    max_position: i64,
    next_id: u64,
    working: Option<StrategyOrderId>,
    cooldown_ns: u64,
    last_action: u64,
}

impl DeclarativeStrategy {
    pub fn from_definition(def: &StrategyDefinition) -> Result<Self, String> {
        let r = def
            .parameters
            .get("rule")
            .ok_or("declarative strategy requires parameters.rule")?;
        let condition = match r
            .get("condition")
            .and_then(|v| v.as_str())
            .unwrap_or("always")
        {
            "always" => Condition::Always,
            "position_positive" => Condition::PositionPositive,
            "position_negative" => Condition::PositionNegative,
            "imbalance_above" => Condition::Imbalance {
                bps: r
                    .get("value")
                    .and_then(|v| v.as_i64())
                    .ok_or("rule.value required")? as i32,
            },
            "spread_at_most" => Condition::Spread {
                ticks: r
                    .get("value")
                    .and_then(|v| v.as_u64())
                    .ok_or("rule.value required")? as u32,
            },
            x => return Err(format!("unsupported condition: {x}")),
        };
        let action = match r.get("action").and_then(|v| v.as_str()).unwrap_or("none") {
            "long" => Action::Long,
            "short" => Action::Short,
            "flatten" => Action::Flatten,
            "none" => Action::None,
            x => return Err(format!("unsupported action: {x}")),
        };
        let qty = Qty::from_whole(r.get("quantity").and_then(|v| v.as_i64()).unwrap_or(1))
            .ok_or_else(|| "quantity overflow".to_string())?;
        Ok(Self {
            condition,
            action,
            qty,
            max_position: def
                .risk
                .max_position
                .saturating_mul(core_types::SCALE_FACTOR),
            next_id: 1,
            working: None,
            cooldown_ns: def.risk.cooldown_ns,
            last_action: 0,
        })
    }
    fn passes(&self, v: &BookSnapshotView) -> bool {
        match self.condition {
            Condition::Always => true,
            Condition::PositionPositive => v.net_position.raw() > 0,
            Condition::PositionNegative => v.net_position.raw() < 0,
            Condition::Imbalance { bps } => {
                sim_runner::top_levels_imbalance_bps(v, 5).unwrap_or(0) >= bps
            }
            Condition::Spread { ticks } => {
                v.best_ask.raw().saturating_sub(v.best_bid.raw()) <= (ticks as i64) * 1_000_000
            }
        }
    }
}
impl ExecutionStrategy for DeclarativeStrategy {
    fn on_book_update<const N: usize>(
        &mut self,
        v: &BookSnapshotView,
        _: &NormalizedEvent,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if !self.passes(v)
            || v.ts.0.saturating_sub(self.last_action) < self.cooldown_ns
            || self.working.is_some()
        {
            return;
        }
        let (side, price) = match self.action {
            Action::Long => (Side::Bid, v.best_ask),
            Action::Short => (Side::Ask, v.best_bid),
            Action::Flatten => {
                if v.net_position.raw() > 0 {
                    (Side::Ask, v.best_bid)
                } else if v.net_position.raw() < 0 {
                    (Side::Bid, v.best_ask)
                } else {
                    return;
                }
            }
            Action::None => return,
        };
        if v.net_position
            .raw()
            .saturating_add(if side == Side::Bid {
                self.qty.raw()
            } else {
                -self.qty.raw()
            })
            .abs()
            > self.max_position
        {
            return;
        }
        let id = StrategyOrderId(self.next_id);
        self.next_id += 1;
        let a = StrategyAction::submit_limit(
            v.ts,
            v.symbol_id,
            id,
            side,
            price,
            self.qty,
            TimeInForce::Ioc,
        );
        if out.try_push(a).is_ok() {
            self.working = Some(id);
            self.last_action = v.ts.0;
        }
    }
    fn on_fill<const N: usize>(
        &mut self,
        f: &StrategyFill,
        _: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if Some(f.strat_order_id) == self.working && f.is_complete != 0 {
            self.working = None;
        }
    }
    fn on_cancel_reject<const N: usize>(
        &mut self,
        id: StrategyOrderId,
        _: TimestampNs,
        _: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if Some(id) == self.working {
            self.working = None;
        }
    }
    fn on_order_result<const N: usize>(
        &mut self,
        o: &OrderSubmitOutcome,
        _: TimestampNs,
        _: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if o.leaves_qty.raw() == 0 {
            self.working = None;
        }
    }
}

impl ExecutionStrategy for ConcreteStrategy {
    fn on_book_update<const N: usize>(
        &mut self,
        v: &BookSnapshotView,
        e: &NormalizedEvent,
        o: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        match self {
            Self::Obim(s) => s.on_book_update(v, e, o),
            Self::MarketMaker(s) => s.on_book_update(v, e, o),
            Self::Declarative(s) => s.on_book_update(v, e, o),
        }
    }
    fn on_fill<const N: usize>(
        &mut self,
        f: &StrategyFill,
        o: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        match self {
            Self::Obim(s) => s.on_fill(f, o),
            Self::MarketMaker(s) => s.on_fill(f, o),
            Self::Declarative(s) => s.on_fill(f, o),
        }
    }
    fn on_cancel_reject<const N: usize>(
        &mut self,
        id: StrategyOrderId,
        t: TimestampNs,
        o: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        match self {
            Self::Obim(s) => s.on_cancel_reject(id, t, o),
            Self::MarketMaker(s) => s.on_cancel_reject(id, t, o),
            Self::Declarative(s) => s.on_cancel_reject(id, t, o),
        }
    }
    fn on_order_result<const N: usize>(
        &mut self,
        x: &OrderSubmitOutcome,
        t: TimestampNs,
        o: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        match self {
            Self::Obim(s) => s.on_order_result(x, t, o),
            Self::MarketMaker(s) => s.on_order_result(x, t, o),
            Self::Declarative(s) => s.on_order_result(x, t, o),
        }
    }
    fn on_cancel_accepted<const N: usize>(
        &mut self,
        id: StrategyOrderId,
        t: TimestampNs,
        o: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        match self {
            Self::Obim(s) => s.on_cancel_accepted(id, t, o),
            Self::MarketMaker(s) => s.on_cancel_accepted(id, t, o),
            Self::Declarative(s) => s.on_cancel_accepted(id, t, o),
        }
    }
}
