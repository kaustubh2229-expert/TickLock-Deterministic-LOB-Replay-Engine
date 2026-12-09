//! L3 order-book imbalance momentum strategy.

use crate::strategy::{BookSnapshotView, ExecutionStrategy, StrategyAction};
use core_types::{Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use matching_sim::{
    OrderSubmitOutcome, StrategyFill, StrategyOrderId, SynthOrderStatus, TimeInForce,
};
use mem_infra::SpscProducer;

/// Exit execution policy for [`OrderBookImbalanceMomentum`].
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum ObimExitPolicy {
    /// Rest a post-only order at the opposite top of book.
    #[default]
    PassiveLimit = 0,
    /// Submit an IOC market action through the existing gateway.
    Ioc = 1,
}

/// Fixed-point, allocation-free OBIM configuration.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ObimConfig {
    pub symbol_id: SymbolId,
    pub depth_levels: usize,
    /// Imbalance thresholds in basis points: 3,500 means 0.35.
    pub entry_threshold_bps: i32,
    pub exit_threshold_bps: i32,
    pub max_abs_position: Qty,
    pub order_qty: Qty,
    pub tick_size_1e8: i64,
    pub max_entry_spread_ticks: i64,
    pub stop_loss_ticks: i64,
    pub take_profit_ticks: i64,
    pub cooldown_ns: u64,
    pub max_active_entry_orders: u32,
    pub exit_policy: ObimExitPolicy,
}

impl Default for ObimConfig {
    fn default() -> Self {
        Self {
            symbol_id: SymbolId(1),
            depth_levels: 5,
            entry_threshold_bps: 3_500,
            exit_threshold_bps: 1_000,
            max_abs_position: Qty::from_raw(50 * SCALE_FACTOR),
            order_qty: Qty::from_raw(5 * SCALE_FACTOR),
            tick_size_1e8: 1_000_000,
            max_entry_spread_ticks: 3,
            stop_loss_ticks: 5,
            take_profit_ticks: 8,
            cooldown_ns: 100_000,
            max_active_entry_orders: 1,
            exit_policy: ObimExitPolicy::PassiveLimit,
        }
    }
}

/// Returns the top-N aggregate imbalance in basis points.
///
/// A one-sided book returns `+10_000` or `-10_000`; an empty book returns `None`.
/// The computation uses `i128` intermediates and never allocates.
#[inline]
#[must_use]
pub fn top_levels_imbalance_bps(view: &BookSnapshotView, depth: usize) -> Option<i32> {
    let depth = depth.max(1);
    let bid: i128 = view
        .bid_levels()
        .iter()
        .take(depth)
        .map(|level| i128::from(level.total_qty.raw().max(0)))
        .sum();
    let ask: i128 = view
        .ask_levels()
        .iter()
        .take(depth)
        .map(|level| i128::from(level.total_qty.raw().max(0)))
        .sum();
    let total = bid + ask;
    if total == 0 {
        return None;
    }
    let numerator = (bid - ask) * 10_000;
    let value = numerator / total;
    Some(value.clamp(-10_000, 10_000) as i32)
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct WorkingOrder {
    id: StrategyOrderId,
    side: Side,
    leaves_raw: i64,
}

/// L3 top-five imbalance momentum strategy using the existing gateway and matcher.
#[derive(Copy, Clone, Debug)]
pub struct OrderBookImbalanceMomentum {
    pub cfg: ObimConfig,
    next_order_id: u64,
    active_entry: Option<WorkingOrder>,
    active_exit: Option<WorkingOrder>,
    cancel_pending_entry: Option<StrategyOrderId>,
    cancel_pending_exit: Option<StrategyOrderId>,
    net_position_raw: i64,
    avg_entry_price: Price,
    last_action_ts: TimestampNs,
    pub entries_submitted: u64,
    pub exits_submitted: u64,
    pub cancel_rejects_seen: u64,
}

impl OrderBookImbalanceMomentum {
    #[must_use]
    pub const fn new(cfg: ObimConfig) -> Self {
        Self {
            cfg,
            next_order_id: 1,
            active_entry: None,
            active_exit: None,
            cancel_pending_entry: None,
            cancel_pending_exit: None,
            net_position_raw: 0,
            avg_entry_price: Price::ZERO,
            last_action_ts: TimestampNs::ZERO,
            entries_submitted: 0,
            exits_submitted: 0,
            cancel_rejects_seen: 0,
        }
    }

    #[inline(always)]
    fn alloc_id(&mut self) -> StrategyOrderId {
        let id = StrategyOrderId(self.next_order_id);
        self.next_order_id = self.next_order_id.wrapping_add(1);
        id
    }

    #[inline]
    fn cooldown_expired(&self, ts: TimestampNs) -> bool {
        ts.saturating_sub(self.last_action_ts) >= self.cfg.cooldown_ns
    }

    #[inline]
    fn spread_within_limit(&self, view: &BookSnapshotView) -> bool {
        if view.has_bid == 0 || view.has_ask == 0 || self.cfg.tick_size_1e8 <= 0 {
            return false;
        }
        let spread = i128::from(view.best_ask.raw()) - i128::from(view.best_bid.raw());
        spread >= 0
            && spread
                <= i128::from(self.cfg.tick_size_1e8)
                    * i128::from(self.cfg.max_entry_spread_ticks.max(0))
    }

    #[inline]
    fn mark_price(view: &BookSnapshotView) -> Price {
        if view.synthetic_mid.raw() > 0 {
            view.synthetic_mid
        } else if view.has_bid != 0 {
            view.best_bid
        } else {
            view.best_ask
        }
    }

    #[inline]
    fn threshold_exit(&self, imbalance_bps: i32) -> bool {
        let pos = self.net_position_raw;
        (pos > 0 && imbalance_bps <= self.cfg.exit_threshold_bps)
            || (pos < 0 && imbalance_bps >= -self.cfg.exit_threshold_bps)
    }

    #[inline]
    fn price_offset(&self, price: Price, ticks: i64) -> Price {
        let raw = i128::from(price.raw()) + i128::from(self.cfg.tick_size_1e8) * i128::from(ticks);
        let clamped = raw.clamp(i128::from(i64::MIN), i128::from(i64::MAX)) as i64;
        Price::from_raw(clamped)
    }

    #[inline]
    fn stop_or_take(&self, view: &BookSnapshotView) -> bool {
        if self.net_position_raw == 0 || self.avg_entry_price == Price::ZERO {
            return false;
        }
        let mark = Self::mark_price(view).raw();
        if self.net_position_raw > 0 {
            (self.cfg.stop_loss_ticks > 0
                && mark
                    <= self
                        .price_offset(self.avg_entry_price, -self.cfg.stop_loss_ticks)
                        .raw())
                || (self.cfg.take_profit_ticks > 0
                    && mark
                        >= self
                            .price_offset(self.avg_entry_price, self.cfg.take_profit_ticks)
                            .raw())
        } else {
            (self.cfg.stop_loss_ticks > 0
                && mark
                    >= self
                        .price_offset(self.avg_entry_price, self.cfg.stop_loss_ticks)
                        .raw())
                || (self.cfg.take_profit_ticks > 0
                    && mark
                        <= self
                            .price_offset(self.avg_entry_price, -self.cfg.take_profit_ticks)
                            .raw())
        }
    }

    #[inline]
    fn cancel_entry<const N: usize>(
        &mut self,
        ts: TimestampNs,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if let Some(order) = self.active_entry {
            if self.cancel_pending_entry.is_none()
                && out
                    .try_push(StrategyAction::cancel(ts, self.cfg.symbol_id, order.id))
                    .is_ok()
            {
                self.cancel_pending_entry = Some(order.id);
                self.last_action_ts = ts;
            }
        }
    }

    #[inline]
    fn cancel_exit<const N: usize>(
        &mut self,
        ts: TimestampNs,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if let Some(order) = self.active_exit {
            if self.cancel_pending_exit.is_none()
                && out
                    .try_push(StrategyAction::cancel(ts, self.cfg.symbol_id, order.id))
                    .is_ok()
            {
                self.cancel_pending_exit = Some(order.id);
                self.last_action_ts = ts;
            }
        }
    }

    #[inline]
    fn submit_exit<const N: usize>(
        &mut self,
        view: &BookSnapshotView,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if self.active_exit.is_some() || self.net_position_raw == 0 {
            return;
        }
        let qty = Qty::from_raw(self.net_position_raw.saturating_abs());
        if qty.raw() <= 0 {
            return;
        }
        let side = if self.net_position_raw > 0 {
            Side::Ask
        } else {
            Side::Bid
        };
        let id = self.alloc_id();
        let action = match self.cfg.exit_policy {
            ObimExitPolicy::Ioc => {
                StrategyAction::submit_market(view.ts, self.cfg.symbol_id, id, side, qty)
            }
            ObimExitPolicy::PassiveLimit => {
                let price = if side == Side::Ask {
                    if view.has_ask == 0 {
                        return;
                    }
                    view.best_ask
                } else {
                    if view.has_bid == 0 {
                        return;
                    }
                    view.best_bid
                };
                StrategyAction::submit_limit(
                    view.ts,
                    self.cfg.symbol_id,
                    id,
                    side,
                    price,
                    qty,
                    TimeInForce::PostOnly,
                )
            }
        };
        if out.try_push(action).is_ok() {
            self.active_exit = Some(WorkingOrder {
                id,
                side,
                leaves_raw: qty.raw(),
            });
            self.exits_submitted = self.exits_submitted.saturating_add(1);
            self.last_action_ts = view.ts;
        }
    }

    #[inline]
    fn apply_fill(&mut self, fill: &StrategyFill) {
        let qty = fill.exec_qty.raw();
        if qty <= 0 {
            return;
        }
        let signed = if fill.side == Side::Bid { qty } else { -qty };
        let old = self.net_position_raw;
        let new = old.saturating_add(signed);
        if old == 0 || (old > 0 && signed > 0) || (old < 0 && signed < 0) {
            if old == 0 {
                self.avg_entry_price = fill.exec_price;
            } else {
                let numerator = i128::from(old.saturating_abs())
                    * i128::from(self.avg_entry_price.raw())
                    + i128::from(signed.saturating_abs()) * i128::from(fill.exec_price.raw());
                let denominator =
                    i128::from(old.saturating_abs()) + i128::from(signed.saturating_abs());
                self.avg_entry_price = Price::from_raw((numerator / denominator) as i64);
            }
        } else if new == 0 {
            self.avg_entry_price = Price::ZERO;
        } else if (old > 0 && new < 0) || (old < 0 && new > 0) {
            self.avg_entry_price = fill.exec_price;
        }
        self.net_position_raw = new;
    }

    #[inline]
    fn update_working_order(order: &mut Option<WorkingOrder>, fill: &StrategyFill) {
        if let Some(current) = order.as_mut() {
            if current.id == fill.strat_order_id {
                current.leaves_raw = current
                    .leaves_raw
                    .saturating_sub(fill.exec_qty.raw())
                    .max(0);
                if fill.is_complete != 0 || current.leaves_raw == 0 {
                    *order = None;
                }
            }
        }
    }

    fn clear_order(&mut self, id: StrategyOrderId) {
        if self.active_entry.is_some_and(|order| order.id == id) {
            self.active_entry = None;
        }
        if self.active_exit.is_some_and(|order| order.id == id) {
            self.active_exit = None;
        }
        if self.cancel_pending_entry == Some(id) {
            self.cancel_pending_entry = None;
        }
        if self.cancel_pending_exit == Some(id) {
            self.cancel_pending_exit = None;
        }
    }
}

impl ExecutionStrategy for OrderBookImbalanceMomentum {
    #[inline]
    fn on_book_update<const N: usize>(
        &mut self,
        view: &BookSnapshotView,
        _l3_event: &protocol_codecs::NormalizedEvent,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if view.symbol_id != self.cfg.symbol_id {
            return;
        }
        let Some(imbalance_bps) = top_levels_imbalance_bps(view, self.cfg.depth_levels) else {
            if self.net_position_raw != 0 {
                self.cancel_entry(view.ts, out);
                self.submit_exit(view, out);
            }
            return;
        };

        if self.net_position_raw != 0 {
            if self.threshold_exit(imbalance_bps) || self.stop_or_take(view) {
                self.cancel_entry(view.ts, out);
                self.submit_exit(view, out);
            } else if (self.net_position_raw > 0 && imbalance_bps < 0)
                || (self.net_position_raw < 0 && imbalance_bps > 0)
            {
                self.cancel_entry(view.ts, out);
                self.submit_exit(view, out);
            }
            return;
        }

        if self.active_exit.is_some() {
            self.cancel_exit(view.ts, out);
            return;
        }

        let desired_side = if imbalance_bps >= self.cfg.entry_threshold_bps {
            Some(Side::Bid)
        } else if imbalance_bps <= -self.cfg.entry_threshold_bps {
            Some(Side::Ask)
        } else {
            None
        };

        if let Some(active) = self.active_entry {
            if desired_side != Some(active.side) {
                self.cancel_entry(view.ts, out);
            }
            return;
        }
        if desired_side.is_none()
            || self.cfg.max_active_entry_orders == 0
            || !self.cooldown_expired(view.ts)
            || !self.spread_within_limit(view)
            || self.cfg.order_qty.raw() <= 0
            || self.cfg.max_abs_position.raw() <= 0
            || self.cfg.order_qty.raw() > self.cfg.max_abs_position.raw()
        {
            return;
        }

        let side = desired_side.expect("checked above");
        let price = if side == Side::Bid {
            view.best_bid
        } else {
            view.best_ask
        };
        let id = self.alloc_id();
        let action = StrategyAction::submit_limit(
            view.ts,
            self.cfg.symbol_id,
            id,
            side,
            price,
            self.cfg.order_qty,
            TimeInForce::PostOnly,
        );
        if out.try_push(action).is_ok() {
            self.active_entry = Some(WorkingOrder {
                id,
                side,
                leaves_raw: self.cfg.order_qty.raw(),
            });
            self.entries_submitted = self.entries_submitted.saturating_add(1);
            self.last_action_ts = view.ts;
        }
    }

    #[inline]
    fn on_fill<const N: usize>(
        &mut self,
        fill: &StrategyFill,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        self.apply_fill(fill);
        Self::update_working_order(&mut self.active_entry, fill);
        Self::update_working_order(&mut self.active_exit, fill);
    }

    #[inline]
    fn on_cancel_reject<const N: usize>(
        &mut self,
        strat_order_id: StrategyOrderId,
        _ts: TimestampNs,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        self.cancel_rejects_seen = self.cancel_rejects_seen.saturating_add(1);
        if self.cancel_pending_entry == Some(strat_order_id) {
            self.cancel_pending_entry = None;
        }
        if self.cancel_pending_exit == Some(strat_order_id) {
            self.cancel_pending_exit = None;
        }
    }

    #[inline]
    fn on_order_result<const N: usize>(
        &mut self,
        outcome: &OrderSubmitOutcome,
        _ts: TimestampNs,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if matches!(
            outcome.status,
            SynthOrderStatus::Rejected | SynthOrderStatus::Canceled | SynthOrderStatus::Filled
        ) && outcome.leaves_qty.raw() == 0
        {
            self.clear_order(outcome.strat_order_id);
        }
    }

    #[inline]
    fn on_cancel_accepted<const N: usize>(
        &mut self,
        strat_order_id: StrategyOrderId,
        _ts: TimestampNs,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        self.clear_order(strat_order_id);
    }
}

#[cfg(test)]
mod tests {
    use super::{top_levels_imbalance_bps, ObimConfig, ObimExitPolicy, OrderBookImbalanceMomentum};
    use crate::strategy::{
        BookSnapshotView, ExecutionStrategy, StrategyAction, StrategyActionKind,
    };
    use core_types::{Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
    use matching_sim::{LiquidityRole, StrategyFill};
    use mem_infra::{ArenaConfig, ArenaMemory, SpscRingBuffer};
    use order_book::PriceLevel;
    use protocol_codecs::NormalizedEvent;

    fn imbalance_for(bid_qty: i64, ask_qty: i64) -> Option<i32> {
        let mut bids = [PriceLevel::default(); 5];
        let mut asks = [PriceLevel::default(); 5];
        bids[0].total_qty = Qty::from_raw(bid_qty);
        bids[0].price = Price::from_whole(100).unwrap();
        bids[0].side = Side::Bid as u8;
        asks[0].total_qty = Qty::from_raw(ask_qty);
        asks[0].price = Price::from_whole(100).unwrap();
        asks[0].side = Side::Ask as u8;
        let view = BookSnapshotView {
            ts: TimestampNs(1),
            best_bid: bids[0].price,
            best_bid_qty: bids[0].total_qty,
            best_ask: asks[0].price,
            best_ask_qty: asks[0].total_qty,
            synthetic_mid: bids[0].price,
            net_position: Qty::ZERO,
            total_net_pnl_1e8: 0,
            bid_levels_ptr: bids.as_ptr(),
            ask_levels_ptr: asks.as_ptr(),
            bid_depth: 1,
            ask_depth: 1,
            symbol_id: SymbolId(1),
            has_bid: 1,
            has_ask: 1,
            _pad: [0; 34],
        };
        top_levels_imbalance_bps(&view, 5)
    }

    #[test]
    fn imbalance_matches_reference_values() {
        assert_eq!(imbalance_for(1500, 500), Some(5000));
        assert_eq!(imbalance_for(500, 1500), Some(-5000));
        assert_eq!(imbalance_for(1000, 1000), Some(0));
        assert_eq!(imbalance_for(0, 0), None);
        assert_eq!(imbalance_for(1500, 0), Some(10_000));
        assert_eq!(imbalance_for(0, 1500), Some(-10_000));
    }

    fn with_view<R>(
        bid_qty: i64,
        ask_qty: i64,
        bid_price: i64,
        ask_price: i64,
        ts: u64,
        f: impl FnOnce(&BookSnapshotView) -> R,
    ) -> R {
        let mut bids = [PriceLevel::default(); 5];
        let mut asks = [PriceLevel::default(); 5];
        bids[0].total_qty = Qty::from_raw(bid_qty);
        bids[0].price = Price::from_raw(bid_price);
        bids[0].side = Side::Bid as u8;
        asks[0].total_qty = Qty::from_raw(ask_qty);
        asks[0].price = Price::from_raw(ask_price);
        asks[0].side = Side::Ask as u8;
        let view = BookSnapshotView {
            ts: TimestampNs(ts),
            best_bid: bids[0].price,
            best_bid_qty: bids[0].total_qty,
            best_ask: asks[0].price,
            best_ask_qty: asks[0].total_qty,
            synthetic_mid: Price::from_raw((bid_price + ask_price) / 2),
            net_position: Qty::ZERO,
            total_net_pnl_1e8: 0,
            bid_levels_ptr: bids.as_ptr(),
            ask_levels_ptr: asks.as_ptr(),
            bid_depth: 1,
            ask_depth: 1,
            symbol_id: SymbolId(1),
            has_bid: 1,
            has_ask: 1,
            _pad: [0; 34],
        };
        f(&view)
    }

    fn next_action(
        strategy: &mut OrderBookImbalanceMomentum,
        view: &BookSnapshotView,
        consumer: &mut mem_infra::SpscConsumer<'_, StrategyAction, 8>,
        producer: &mut mem_infra::SpscProducer<'_, StrategyAction, 8>,
    ) -> Option<StrategyAction> {
        strategy.on_book_update(view, &NormalizedEvent::default(), producer);
        consumer.try_pop()
    }

    #[test]
    fn boundaries_spread_and_working_order_limit_are_enforced() {
        let arena = ArenaMemory::new(ArenaConfig::new(64 * 1024)).unwrap();
        let ring = SpscRingBuffer::<StrategyAction, 8>::new_in(&arena).unwrap();
        let (mut producer, mut consumer) = ring.split();
        let mut strategy = OrderBookImbalanceMomentum::new(ObimConfig::default());

        with_view(
            1350,
            650,
            100 * SCALE_FACTOR,
            100 * SCALE_FACTOR + 1_000_000,
            100_000,
            |view| {
                assert_eq!(top_levels_imbalance_bps(view, 5), Some(3500));
                assert!(strategy.spread_within_limit(view));
                let action =
                    next_action(&mut strategy, view, &mut consumer, &mut producer).unwrap();
                assert_eq!(action.kind, StrategyActionKind::SubmitLimit);
                assert_eq!(action.side, Side::Bid);
                assert_eq!(action.qty, Qty::from_whole(5).unwrap());
                assert!(next_action(&mut strategy, view, &mut consumer, &mut producer).is_none());
            },
        );

        with_view(
            1500,
            500,
            100 * SCALE_FACTOR,
            100 * SCALE_FACTOR + 4_000_000,
            200_000,
            |view| {
                assert!(next_action(&mut strategy, view, &mut consumer, &mut producer).is_none());
            },
        );
    }

    #[test]
    fn partial_fill_and_passive_exit_do_not_reverse_position() {
        let arena = ArenaMemory::new(ArenaConfig::new(64 * 1024)).unwrap();
        let ring = SpscRingBuffer::<StrategyAction, 8>::new_in(&arena).unwrap();
        let (mut producer, mut consumer) = ring.split();
        let mut strategy = OrderBookImbalanceMomentum::new(ObimConfig::default());

        with_view(
            1500,
            500,
            100 * SCALE_FACTOR,
            100 * SCALE_FACTOR + 1_000_000,
            100_000,
            |view| {
                let entry = next_action(&mut strategy, view, &mut consumer, &mut producer).unwrap();
                let fill = StrategyFill {
                    strat_order_id: entry.strat_order_id,
                    ts: view.ts,
                    exec_price: entry.price,
                    exec_qty: Qty::from_whole(2).unwrap(),
                    leaves_qty: Qty::from_whole(3).unwrap(),
                    side: Side::Bid,
                    liquidity: LiquidityRole::Maker,
                    is_complete: 0,
                    ..StrategyFill::default()
                };
                strategy.on_fill(&fill, &mut producer);
                with_view(
                    1000,
                    1000,
                    view.best_bid.raw(),
                    view.best_ask.raw(),
                    200_000,
                    |neutral| {
                        assert_eq!(top_levels_imbalance_bps(neutral, 5), Some(0));
                        let cancel =
                            next_action(&mut strategy, neutral, &mut consumer, &mut producer)
                                .unwrap();
                        assert_eq!(cancel.kind, StrategyActionKind::Cancel);
                        strategy.on_cancel_accepted(
                            cancel.strat_order_id,
                            neutral.ts,
                            &mut producer,
                        );
                        assert_eq!(strategy.net_position_raw, 2 * SCALE_FACTOR);
                        assert!(strategy.active_entry.is_none());
                        assert!(strategy.active_exit.is_some());
                        assert!(strategy.threshold_exit(0));
                        assert!(!strategy.stop_or_take(neutral));
                        let exit =
                            next_action(&mut strategy, neutral, &mut consumer, &mut producer)
                                .unwrap();
                        assert_eq!(exit.kind, StrategyActionKind::SubmitLimit);
                        assert_eq!(exit.side, Side::Ask);
                        assert_eq!(exit.qty, Qty::from_whole(2).unwrap());
                    },
                );
            },
        );
    }

    #[test]
    fn ioc_exit_uses_existing_market_action() {
        let arena = ArenaMemory::new(ArenaConfig::new(64 * 1024)).unwrap();
        let ring = SpscRingBuffer::<StrategyAction, 8>::new_in(&arena).unwrap();
        let (mut producer, mut consumer) = ring.split();
        let mut cfg = ObimConfig::default();
        cfg.exit_policy = ObimExitPolicy::Ioc;
        let mut strategy = OrderBookImbalanceMomentum::new(cfg);

        with_view(
            1500,
            500,
            100 * SCALE_FACTOR,
            100 * SCALE_FACTOR + 1_000_000,
            100_000,
            |view| {
                let entry = next_action(&mut strategy, view, &mut consumer, &mut producer).unwrap();
                strategy.on_fill(
                    &StrategyFill {
                        strat_order_id: entry.strat_order_id,
                        exec_price: entry.price,
                        exec_qty: Qty::from_whole(5).unwrap(),
                        leaves_qty: Qty::ZERO,
                        side: Side::Bid,
                        is_complete: 1,
                        ..StrategyFill::default()
                    },
                    &mut producer,
                );
                with_view(
                    1000,
                    1000,
                    view.best_bid.raw(),
                    view.best_ask.raw(),
                    200_000,
                    |neutral| {
                        let exit =
                            next_action(&mut strategy, neutral, &mut consumer, &mut producer)
                                .unwrap();
                        assert_eq!(exit.kind, StrategyActionKind::SubmitMarket);
                        assert_eq!(exit.side, Side::Ask);
                        assert_eq!(exit.qty, Qty::from_whole(5).unwrap());
                    },
                );
            },
        );
    }
}
