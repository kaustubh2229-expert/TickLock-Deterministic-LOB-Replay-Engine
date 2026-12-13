#![deny(unsafe_op_in_unsafe_fn, clippy::float_arithmetic, clippy::float_cmp)]

pub mod flat_map;
pub mod microstructure;
pub mod types;

pub use flat_map::{FlatMapInsertError, FlatU64Map};
pub use microstructure::{
    indicative_auction, AllocationPolicy, AuctionResult, ExecutionConstraint,
    InstitutionalOrderType, LeadMarketMaker, OrderInstructions, PriceTime, ProRata,
};
pub use types::{
    FeeSchedule, FillMode, FillProbabilityBounds, IcebergConfig, LiquidityRole, OrderSubmitOutcome,
    SimConfig, SimError, SimMetrics, StrategyFill, StrategyOrderId, SynthOrderStatus,
    SyntheticOrder, TimeInForce, BPS_DENOM,
};

use core::marker::PhantomData;
use core_types::{OrderId, Price, Qty, Side, TimestampNs};
use mem_infra::{ArenaMemory, SlabAllocator, SlabIndex};
use order_book::{FillRecord, LimitOrderBook, NO_INDEX};
use protocol_codecs::{EventKind, NormalizedEvent};

const ICEBERG_RING_CAP: usize = 32;

#[derive(Copy, Clone, Debug, Default)]
struct DepletionEvent {
    price: Price,
    ts: TimestampNs,
    side: u8,
    valid: u8,
}

/// Fixed-size stack ring buffer detecting post-fill iceberg peak replenishments without heap allocation.
#[derive(Copy, Clone, Debug)]
struct IcebergTracker {
    ring: [DepletionEvent; ICEBERG_RING_CAP],
    cursor: usize,
}

impl Default for IcebergTracker {
    fn default() -> Self {
        Self::new()
    }
}

impl IcebergTracker {
    const fn new() -> Self {
        Self {
            ring: [DepletionEvent {
                price: Price::ZERO,
                ts: TimestampNs::ZERO,
                side: 0,
                valid: 0,
            }; ICEBERG_RING_CAP],
            cursor: 0,
        }
    }

    #[inline]
    fn record_full_execution(&mut self, side: Side, price: Price, ts: TimestampNs) {
        self.ring[self.cursor] = DepletionEvent {
            price,
            ts,
            side: side as u8,
            valid: 1,
        };
        self.cursor = (self.cursor + 1) & (ICEBERG_RING_CAP - 1);
    }

    /// Consumes a matching recent full depletion at `(side, price)` within `window_ns`.
    #[inline]
    fn match_replenishment(
        &mut self,
        side: Side,
        price: Price,
        ts: TimestampNs,
        window_ns: u64,
    ) -> bool {
        if window_ns == 0 {
            return false;
        }
        let side_u8 = side as u8;
        for entry in &mut self.ring {
            if entry.valid != 0
                && entry.side == side_u8
                && entry.price == price
                && ts.saturating_sub(entry.ts) <= window_ns
            {
                entry.valid = 0;
                return true;
            }
        }
        false
    }
}

/// Exact integer basis-point scaling (`(qty * bps) / 10_000`, zero floats).
#[inline(always)]
const fn scale_by_bps(qty_raw: i64, bps: u32) -> i64 {
    if bps == 0 || qty_raw <= 0 {
        return 0;
    }
    if bps == 10_000 {
        return qty_raw;
    }
    (((qty_raw as i128) * (bps as i128)) / BPS_DENOM) as i64
}

/// Exact integer proportional split: `floor(cancel_qty * qty_ahead / (qty_ahead + qty_behind))`.
#[inline(always)]
const fn proportional_cancel_ahead(cancel_raw: i64, ahead_raw: i64, behind_raw: i64) -> i64 {
    if cancel_raw <= 0 || ahead_raw <= 0 {
        return 0;
    }
    if behind_raw <= 0 {
        return if cancel_raw < ahead_raw {
            cancel_raw
        } else {
            ahead_raw
        };
    }
    let total = (ahead_raw as i128) + (behind_raw as i128);
    let share = ((cancel_raw as i128) * (ahead_raw as i128)) / total;
    let clamped = if share > ahead_raw as i128 {
        ahead_raw as i128
    } else {
        share
    };
    clamped as i64
}

/// Zero-allocation L3 FIFO queue-position simulator tracking synthetic strategy orders
/// alongside a historical `LimitOrderBook` without mutating historical `OrderId` namespaces.
pub struct MatchingSimulator<'arena, A = PriceTime>
where
    A: AllocationPolicy,
{
    config: SimConfig,
    synth_slab: SlabAllocator<'arena, SyntheticOrder>,
    synth_map: FlatU64Map<'arena, SlabIndex>,
    hist_seq_map: FlatU64Map<'arena, u64>,
    active_head: SlabIndex,
    active_tail: SlabIndex,
    next_hist_seq: u64,
    next_synth_seq: u64,
    iceberg_tracker: IcebergTracker,
    metrics: SimMetrics,
    allocation_policy: PhantomData<A>,
}
impl<'arena, A: AllocationPolicy> MatchingSimulator<'arena, A> {
    /// Carves all synthetic order slabs and lookup maps from `arena` during `SimPhase::Init`.
    pub fn new_in_with_policy(
        arena: &'arena ArenaMemory,
        config: SimConfig,
    ) -> Result<Self, SimError> {
        let synth_slab = SlabAllocator::new_in(arena, config.max_strategy_orders)?;
        let synth_map = FlatU64Map::new_in(arena, config.max_strategy_orders as usize)?;
        let hist_seq_map = FlatU64Map::new_in(arena, config.max_historical_orders)?;

        Ok(Self {
            config,
            synth_slab,
            synth_map,
            hist_seq_map,
            active_head: NO_INDEX,
            active_tail: NO_INDEX,
            next_hist_seq: 0,
            next_synth_seq: 0,
            iceberg_tracker: IcebergTracker::new(),
            metrics: SimMetrics::default(),
            allocation_policy: PhantomData,
        })
    }

    #[inline]
    #[must_use]
    pub const fn config(&self) -> &SimConfig {
        &self.config
    }

    #[inline]
    #[must_use]
    pub const fn metrics(&self) -> SimMetrics {
        self.metrics
    }

    #[inline]
    #[must_use]
    pub const fn active_strategy_order_count(&self) -> u32 {
        self.synth_slab.len()
    }

    #[inline]
    #[must_use]
    pub fn get_strategy_order(&self, strat_id: StrategyOrderId) -> Option<&SyntheticOrder> {
        let idx = self.synth_map.get(strat_id.0)?;
        self.synth_slab.get(idx)
    }

    /// Submits a synthetic strategy **market order** sweeping opposing resting levels in `book`
    /// without mutating the historical `LimitOrderBook`. Emits exact taker fills and fees.
    pub fn submit_market_order(
        &mut self,
        book: &LimitOrderBook<'_>,
        strat_id: StrategyOrderId,
        side: Side,
        qty: Qty,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<OrderSubmitOutcome, SimError> {
        if qty.raw() <= 0 {
            return Err(SimError::InvalidQty);
        }
        if self.synth_map.get(strat_id.0).is_some() {
            return Err(SimError::DuplicateStrategyOrderId(strat_id));
        }

        let (filled_raw, fill_count) =
            self.sweep_opposing_book(book, strat_id, side, None, qty.raw(), ts, fills_out);
        let leaves_raw = qty.raw() - filled_raw;
        let status = if leaves_raw == 0 {
            SynthOrderStatus::Filled
        } else {
            SynthOrderStatus::Canceled
        };

        Ok(OrderSubmitOutcome {
            strat_order_id: strat_id,
            status,
            filled_qty: Qty::from_raw(filled_raw),
            leaves_qty: Qty::from_raw(leaves_raw),
            fill_count,
            initial_qty_ahead: Qty::ZERO,
            initial_hidden_ahead: Qty::ZERO,
        })
    }

    /// Submits a synthetic strategy **limit order** at a known insertion timestamp (`exact_anchor = true`).
    /// Marketable quantity immediately sweeps opposing historical levels (taker fees); remaining
    /// quantity rests in `MatchingSimulator` with exact FIFO `qty_ahead`/`qty_behind` tracking.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_limit_order(
        &mut self,
        book: &LimitOrderBook<'_>,
        strat_id: StrategyOrderId,
        side: Side,
        price: Price,
        qty: Qty,
        tif: TimeInForce,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<OrderSubmitOutcome, SimError> {
        self.submit_limit_order_internal(book, strat_id, side, price, qty, tif, ts, true, fills_out)
    }

    /// Submits an institutional order using the exchange-rule instruction layer. Pegged prices
    /// are resolved from the immutable historical top of book; FOK and MinQty are rejected before
    /// any sweep mutates simulator state. The allocation policy remains a compile-time type
    /// parameter on `MatchingSimulator`.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_order_instructions(
        &mut self,
        book: &LimitOrderBook<'_>,
        strat_id: StrategyOrderId,
        side: Side,
        price: Price,
        qty: Qty,
        instructions: OrderInstructions,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<OrderSubmitOutcome, SimError> {
        let resolved_price = match instructions.order_type {
            InstitutionalOrderType::Limit | InstitutionalOrderType::Iceberg => Some(price),
            InstitutionalOrderType::PrimaryPeg => match side {
                Side::Bid => book.best_bid(),
                Side::Ask => book.best_ask(),
            },
            InstitutionalOrderType::MidpointPeg => {
                book.best_bid().zip(book.best_ask()).map(|(bid, ask)| {
                    Price::from_raw((bid.raw() as i128 + ask.raw() as i128) as i64 / 2)
                })
            }
            InstitutionalOrderType::MarketPeg => match side {
                Side::Bid => book.best_ask(),
                Side::Ask => book.best_bid(),
            },
        };
        let Some(resolved_price) = resolved_price else {
            return Ok(OrderSubmitOutcome {
                strat_order_id: strat_id,
                status: SynthOrderStatus::Canceled,
                filled_qty: Qty::ZERO,
                leaves_qty: Qty::ZERO,
                fill_count: 0,
                initial_qty_ahead: Qty::ZERO,
                initial_hidden_ahead: Qty::ZERO,
            });
        };

        let available = self.available_cross_qty(book, side, resolved_price);
        if !OrderInstructions::can_execute(
            Qty::from_raw(available),
            qty,
            instructions.constraint,
            instructions.min_qty,
        ) {
            return Ok(OrderSubmitOutcome {
                strat_order_id: strat_id,
                status: SynthOrderStatus::Canceled,
                filled_qty: Qty::ZERO,
                leaves_qty: Qty::ZERO,
                fill_count: 0,
                initial_qty_ahead: Qty::ZERO,
                initial_hidden_ahead: Qty::ZERO,
            });
        }

        let tif = match instructions.constraint {
            ExecutionConstraint::Ioc => TimeInForce::Ioc,
            ExecutionConstraint::Fok => TimeInForce::Fok,
            ExecutionConstraint::Gtc | ExecutionConstraint::MinQty => TimeInForce::Gtc,
        };
        self.submit_limit_order(
            book,
            strat_id,
            side,
            resolved_price,
            qty,
            tif,
            ts,
            fills_out,
        )
    }

    /// Submits a synthetic resting limit order without an exact historical timestamp anchor,
    /// enabling deterministic `i128` proportional `qty_ahead` decay on cancels in `ExactFifo` mode.
    #[allow(clippy::too_many_arguments)]
    pub fn submit_limit_order_proportional(
        &mut self,
        book: &LimitOrderBook<'_>,
        strat_id: StrategyOrderId,
        side: Side,
        price: Price,
        qty: Qty,
        tif: TimeInForce,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<OrderSubmitOutcome, SimError> {
        self.submit_limit_order_internal(
            book, strat_id, side, price, qty, tif, ts, false, fills_out,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn submit_limit_order_internal(
        &mut self,
        book: &LimitOrderBook<'_>,
        strat_id: StrategyOrderId,
        side: Side,
        price: Price,
        qty: Qty,
        tif: TimeInForce,
        ts: TimestampNs,
        exact_anchor: bool,
        fills_out: &mut [StrategyFill],
    ) -> Result<OrderSubmitOutcome, SimError> {
        if qty.raw() <= 0 {
            return Err(SimError::InvalidQty);
        }
        if self.synth_map.get(strat_id.0).is_some() {
            return Err(SimError::DuplicateStrategyOrderId(strat_id));
        }

        // Check if limit price crosses current historical opposing top-of-book.
        let crosses = match side {
            Side::Bid => book.best_ask().is_some_and(|ask| price >= ask),
            Side::Ask => book.best_bid().is_some_and(|bid| price <= bid),
        };

        if tif == TimeInForce::PostOnly && crosses {
            return Ok(OrderSubmitOutcome {
                strat_order_id: strat_id,
                status: SynthOrderStatus::Rejected,
                filled_qty: Qty::ZERO,
                leaves_qty: Qty::ZERO,
                fill_count: 0,
                initial_qty_ahead: Qty::ZERO,
                initial_hidden_ahead: Qty::ZERO,
            });
        }

        // FOK must be rejected before the sweep mutates the book or emits fills.
        // The historical book is the authoritative executable liquidity source here;
        // synthetic resting liquidity is deliberately not counted as contra liquidity.
        if tif == TimeInForce::Fok
            && (!crosses || self.available_cross_qty(book, side, price) < qty.raw())
        {
            return Ok(OrderSubmitOutcome {
                strat_order_id: strat_id,
                status: SynthOrderStatus::Canceled,
                filled_qty: Qty::ZERO,
                leaves_qty: Qty::ZERO,
                fill_count: 0,
                initial_qty_ahead: Qty::ZERO,
                initial_hidden_ahead: Qty::ZERO,
            });
        }

        let mut filled_raw = 0i64;
        let mut fill_count = 0usize;

        if crosses {
            let (f, c) = self.sweep_opposing_book(
                book,
                strat_id,
                side,
                Some(price),
                qty.raw(),
                ts,
                fills_out,
            );
            filled_raw = f;
            fill_count = c;
        }

        let leaves_raw = qty.raw() - filled_raw;
        if leaves_raw == 0 {
            return Ok(OrderSubmitOutcome {
                strat_order_id: strat_id,
                status: SynthOrderStatus::Filled,
                filled_qty: Qty::from_raw(filled_raw),
                leaves_qty: Qty::ZERO,
                fill_count,
                initial_qty_ahead: Qty::ZERO,
                initial_hidden_ahead: Qty::ZERO,
            });
        }

        if tif == TimeInForce::Ioc || tif == TimeInForce::Fok {
            return Ok(OrderSubmitOutcome {
                strat_order_id: strat_id,
                status: SynthOrderStatus::Canceled,
                filled_qty: Qty::from_raw(filled_raw),
                leaves_qty: Qty::ZERO,
                fill_count,
                initial_qty_ahead: Qty::ZERO,
                initial_hidden_ahead: Qty::ZERO,
            });
        }

        // Compute initial visible queue ahead = historical level qty + any earlier resting synthetic orders at (side, price).
        let hist_level_qty = Self::lookup_book_level_qty(book, side, price);
        let earlier_synth_qty = self.sum_resting_synth_qty_and_add_behind(side, price, leaves_raw);
        let initial_ahead_raw = hist_level_qty.saturating_add(earlier_synth_qty);

        let initial_hidden_raw = match self.config.fill_mode {
            FillMode::Optimistic => 0,
            FillMode::ExactFifo | FillMode::Conservative => {
                scale_by_bps(hist_level_qty, self.config.iceberg.initial_hidden_ratio_bps)
            }
        };

        self.next_synth_seq = self.next_synth_seq.wrapping_add(1);
        let status = if filled_raw > 0 {
            SynthOrderStatus::PartiallyFilled
        } else {
            SynthOrderStatus::Resting
        };

        let order = SyntheticOrder {
            strat_order_id: strat_id,
            price,
            orig_qty: qty,
            leaves_qty: Qty::from_raw(leaves_raw),
            filled_qty: Qty::from_raw(filled_raw),
            qty_ahead: Qty::from_raw(initial_ahead_raw),
            qty_behind: Qty::ZERO,
            hidden_qty_ahead: Qty::from_raw(initial_hidden_raw),
            insert_ts: ts,
            insert_hist_seq: self.next_hist_seq,
            insert_synth_seq: self.next_synth_seq,
            cumulative_fees_1e8: 0,
            iceberg_replenish_count: 0,
            prev_active: self.active_tail,
            next_active: NO_INDEX,
            symbol_id: self.config.symbol_id,
            side,
            status,
            has_exact_anchor: exact_anchor as u8,
            post_only: (tif == TimeInForce::PostOnly) as u8,
            _pad: [0u8; 12],
        };

        let slot_idx = self
            .synth_slab
            .alloc(order)
            .map_err(|_| SimError::StrategyCapacityExceeded)?;

        match self.synth_map.insert(strat_id.0, slot_idx) {
            Ok(true) => {}
            Ok(false) => {
                let _ = self.synth_slab.free(slot_idx);
                return Err(SimError::DuplicateStrategyOrderId(strat_id));
            }
            Err(FlatMapInsertError::Capacity) => {
                let _ = self.synth_slab.free(slot_idx);
                return Err(SimError::StrategyCapacityExceeded);
            }
        }
        // Link into active intrusive doubly-linked list in O(1).
        if self.active_tail != NO_INDEX {
            let tail = self
                .synth_slab
                .get_mut(self.active_tail)
                .expect("active_tail must be occupied");
            tail.next_active = slot_idx;
        } else {
            self.active_head = slot_idx;
        }
        self.active_tail = slot_idx;

        Ok(OrderSubmitOutcome {
            strat_order_id: strat_id,
            status,
            filled_qty: Qty::from_raw(filled_raw),
            leaves_qty: Qty::from_raw(leaves_raw),
            fill_count,
            initial_qty_ahead: Qty::from_raw(initial_ahead_raw),
            initial_hidden_ahead: Qty::from_raw(initial_hidden_raw),
        })
    }

    /// O(1) cancellation of a resting synthetic strategy order without touching historical `book`.
    pub fn cancel_strategy_order(
        &mut self,
        strat_id: StrategyOrderId,
    ) -> Result<SyntheticOrder, SimError> {
        let idx = self
            .synth_map
            .get(strat_id.0)
            .ok_or(SimError::StrategyOrderNotFound(strat_id))?;

        let mut removed = *self
            .synth_slab
            .get(idx)
            .expect("mapped strategy order must exist");
        removed.status = SynthOrderStatus::Canceled;
        self.remove_synth_order_by_index(idx);

        // Maintain exact intra-strategy FIFO consistency for other resting strategy orders at same level.
        self.adjust_peer_synth_orders_on_cancel(&removed);
        Ok(removed)
    }

    /// Modifies a resting synthetic strategy order.
    /// - Same price and `new_qty <= leaves_qty`: O(1) in-place reduction preserving queue priority.
    /// - Otherwise: cancels and re-submits at the back of the queue.
    #[allow(clippy::too_many_arguments)]
    pub fn modify_strategy_order(
        &mut self,
        book: &LimitOrderBook<'_>,
        strat_id: StrategyOrderId,
        new_price: Price,
        new_qty: Qty,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<OrderSubmitOutcome, SimError> {
        if new_qty.raw() <= 0 {
            return Err(SimError::InvalidQty);
        }
        let idx = self
            .synth_map
            .get(strat_id.0)
            .ok_or(SimError::StrategyOrderNotFound(strat_id))?;

        let existing = *self
            .synth_slab
            .get(idx)
            .expect("mapped strategy order must exist");

        if new_price == existing.price && new_qty.raw() <= existing.leaves_qty.raw() {
            let dec = existing.leaves_qty.raw() - new_qty.raw();
            if dec > 0 {
                if let Some(o) = self.synth_slab.get_mut(idx) {
                    o.leaves_qty = new_qty;
                }
                let mut delta_order = existing;
                delta_order.leaves_qty = Qty::from_raw(dec);
                self.adjust_peer_synth_orders_on_cancel(&delta_order);
            }
            return Ok(OrderSubmitOutcome {
                strat_order_id: strat_id,
                status: existing.status,
                filled_qty: existing.filled_qty,
                leaves_qty: new_qty,
                fill_count: 0,
                initial_qty_ahead: existing.qty_ahead,
                initial_hidden_ahead: existing.hidden_qty_ahead,
            });
        }

        let tif = if existing.post_only != 0 {
            TimeInForce::PostOnly
        } else {
            TimeInForce::Gtc
        };
        self.cancel_strategy_order(strat_id)?;
        self.submit_limit_order_internal(
            book,
            strat_id,
            existing.side,
            new_price,
            new_qty,
            tif,
            ts,
            existing.has_exact_anchor != 0,
            fills_out,
        )
    }

    // ======================================================================== =
    // Historical L3 Replay Hooks (drive LimitOrderBook + update synthetic queue)
    // ======================================================================== =

    /// Replays a historical `Add` (`A`/`F`), updates `book` and `hist_seq_map`, detects iceberg
    /// replenishment, and advances synthetic queues for any crossing fills.
    #[allow(clippy::too_many_arguments)]
    pub fn on_historical_add(
        &mut self,
        book: &mut LimitOrderBook<'_>,
        hist_order_id: OrderId,
        side: Side,
        price: Price,
        qty: Qty,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<usize, SimError> {
        let mut hist_fills = [FillRecord::default(); 32];
        let outcome = book.add_limit_order(hist_order_id, side, price, qty, ts, &mut hist_fills)?;

        let mut synth_fill_count = 0usize;

        // 1. If the incoming historical order crossed opposing resting liquidity, propagate those executions.
        let opp_side = side.opposite();
        for f in hist_fills
            .iter()
            .take(outcome.fill_count.min(hist_fills.len()))
        {
            if f.resting_fully_filled != 0 {
                let _ = self.hist_seq_map.remove(f.resting_order_id.0);
                self.iceberg_tracker
                    .record_full_execution(opp_side, f.exec_price, ts);
            }
            let fill_start = synth_fill_count.min(fills_out.len());
            synth_fill_count += self.apply_lit_execution_at_level(
                opp_side,
                f.exec_price,
                f.exec_qty.raw(),
                ts,
                &mut fills_out[fill_start..],
            );
        }

        // 2. If the historical order rested passively, register arrival seq and update `qty_behind` + iceberg model.
        if outcome.resting_slab_idx.is_some() {
            self.next_hist_seq = self.next_hist_seq.wrapping_add(1);
            let seq = self.next_hist_seq;
            self.hist_seq_map
                .insert(hist_order_id.0, seq)
                .map_err(|_| SimError::HistoricalSeqCapacityExceeded)?;

            let is_iceberg = self.iceberg_tracker.match_replenishment(
                side,
                price,
                ts,
                self.config.iceberg.replenish_window_ns,
            );
            if is_iceberg {
                self.metrics.iceberg_replenishments_detected += 1;
            }
            let leaves_raw = outcome.leaves_qty.raw();
            let mut cur = self.active_head;
            while cur != NO_INDEX {
                let next = {
                    let s = self
                        .synth_slab
                        .get_mut(cur)
                        .expect("active synth node must exist");
                    if s.side == side && s.price == price {
                        s.qty_behind = Qty::from_raw(s.qty_behind.raw().saturating_add(leaves_raw));
                        if is_iceberg
                            && s.iceberg_replenish_count
                                < self.config.iceberg.max_replenishments_per_order
                        {
                            s.iceberg_replenish_count += 1;
                            let reserve =
                                scale_by_bps(leaves_raw, self.config.iceberg.replenish_reserve_bps);
                            match self.config.fill_mode {
                                FillMode::Optimistic => {}
                                FillMode::ExactFifo => {
                                    // Replenished displayed peak goes to `qty_behind`; remaining hidden reserve
                                    // only competes against dark `'P'` trades.
                                    if s.hidden_qty_ahead.raw() == 0 {
                                        s.hidden_qty_ahead = Qty::from_raw(reserve);
                                    }
                                }
                                FillMode::Conservative => {
                                    // Worst-case bound: iceberg reserve competes ahead of our resting order.
                                    s.hidden_qty_ahead = Qty::from_raw(
                                        s.hidden_qty_ahead.raw().saturating_add(reserve),
                                    );
                                }
                            }
                        }
                    }
                    s.next_active
                };
                cur = next;
            }
        }
        Ok(synth_fill_count)
    }

    /// Replays a historical `Cancel` / `Delete` (`X`/`D`) and decrements `qty_ahead`/`qty_behind`
    /// using exact order-ID arrival position, proportional decay, or mode bounds.
    pub fn on_historical_cancel(
        &mut self,
        book: &mut LimitOrderBook<'_>,
        hist_order_id: OrderId,
        cancel_qty: Option<Qty>,
    ) -> Result<(), SimError> {
        let Some(node) = book.get_order(hist_order_id).copied() else {
            return Ok(());
        };
        let hist_seq = self.hist_seq_map.get(hist_order_id.0);

        let res = book.cancel_order(hist_order_id, cancel_qty)?;
        if res.removed_order {
            let _ = self.hist_seq_map.remove(hist_order_id.0);
        }

        self.apply_historical_cancel_to_synth(
            node.side,
            node.price,
            res.reduced_qty.raw(),
            node.entry_ts,
            hist_seq,
        );
        Ok(())
    }

    /// Replays a historical lit `Execute` (`E`/`C`), depletes `qty_ahead` first, fills synthetic
    /// strategy orders partially or completely with exact maker fees, and records iceberg depletions.
    pub fn on_historical_execute(
        &mut self,
        book: &mut LimitOrderBook<'_>,
        hist_order_id: OrderId,
        exec_qty: Qty,
        exec_price_override: Option<Price>,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<usize, SimError> {
        let Some(node) = book.get_order(hist_order_id).copied() else {
            return Ok(0);
        };

        let res = book.execute_order(hist_order_id, exec_qty)?;
        if res.removed_order {
            let _ = self.hist_seq_map.remove(hist_order_id.0);
            self.iceberg_tracker
                .record_full_execution(node.side, node.price, ts);
        }

        let effective_price = exec_price_override.unwrap_or(node.price);
        let fill_count = self.apply_lit_execution_at_level(
            node.side,
            effective_price,
            res.reduced_qty.raw(),
            ts,
            fills_out,
        );

        Ok(fill_count)
    }

    /// Replays a historical non-cross / hidden `Trade` (`P`) at `trade_price` for `trade_qty`.
    /// Passing `resting_side = None` matches whichever side has resting synthetic orders at or
    /// strictly worse than `trade_price`.
    pub fn on_historical_trade(
        &mut self,
        resting_side: Option<Side>,
        trade_price: Price,
        trade_qty: Qty,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> usize {
        if trade_qty.raw() <= 0 {
            return 0;
        }

        let mut emitted = 0usize;
        let mut cur = self.active_head;

        while cur != NO_INDEX {
            let (next, side, s_price) = {
                let s = self
                    .synth_slab
                    .get(cur)
                    .expect("active synth node must exist");
                (s.next_active, s.side, s.price)
            };

            if let Some(filter_side) = resting_side {
                if side != filter_side {
                    cur = next;
                    continue;
                }
            }

            let is_at_price = s_price == trade_price;
            let is_through = match side {
                Side::Bid => trade_price < s_price,
                Side::Ask => trade_price > s_price,
            };

            if !is_at_price && !is_through {
                cur = next;
                continue;
            }

            let fill_opt = self.apply_p_trade_to_order(cur, trade_qty.raw(), is_through, ts);
            if let Some(fill) = fill_opt {
                if emitted < fills_out.len() {
                    fills_out[emitted] = fill;
                }
                emitted += 1;
                if fill.is_complete != 0 {
                    self.remove_synth_order_by_index(cur);
                }
            }

            cur = next;
        }

        emitted
    }

    /// Replays a historical `Replace` (`U`) preserving exact FIFO order on in-place size drops
    /// and treating price/size-increase replaces as cancel + re-add.
    #[allow(clippy::too_many_arguments)]
    pub fn on_historical_replace(
        &mut self,
        book: &mut LimitOrderBook<'_>,
        orig_order_id: OrderId,
        new_order_id: OrderId,
        new_price: Price,
        new_qty: Qty,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> Result<usize, SimError> {
        let Some(old_node) = book.get_order(orig_order_id).copied() else {
            return Ok(0);
        };
        let old_seq = self.hist_seq_map.get(orig_order_id.0);

        // In-place size decrease at identical price preserves queue priority.
        if new_price == old_node.price && new_qty.raw() <= old_node.qty.raw() {
            let dec = old_node.qty.raw() - new_qty.raw();
            let mut dummy_fills = [FillRecord::default(); 4];
            book.modify_order(
                orig_order_id,
                new_order_id,
                new_price,
                new_qty,
                ts,
                &mut dummy_fills,
            )?;

            if orig_order_id != new_order_id {
                let _ = self.hist_seq_map.remove(orig_order_id.0);
                if let Some(seq) = old_seq {
                    let _ = self.hist_seq_map.insert(new_order_id.0, seq);
                }
            }

            if dec > 0 {
                self.apply_historical_cancel_to_synth(
                    old_node.side,
                    old_node.price,
                    dec,
                    old_node.entry_ts,
                    old_seq,
                );
            }
            return Ok(0);
        }

        // Price change or size increase loses priority: full cancel old + add new.
        self.on_historical_cancel(book, orig_order_id, None)?;
        self.on_historical_add(
            book,
            new_order_id,
            old_node.side,
            new_price,
            new_qty,
            ts,
            fills_out,
        )
    }

    /// Convenience bridge consuming `protocol_codecs::NormalizedEvent` directly from ITCH/ FAST replay.
    pub fn on_normalized_event(
        &mut self,
        book: &mut LimitOrderBook<'_>,
        ev: &NormalizedEvent,
        fills_out: &mut [StrategyFill],
    ) -> Result<usize, SimError> {
        if ev.symbol_id != self.config.symbol_id {
            return Ok(0);
        }

        match ev.kind {
            EventKind::AddOrder => {
                if let Some(a) = ev.as_add() {
                    return self.on_historical_add(
                        book,
                        a.order_id,
                        a.side,
                        a.price,
                        a.qty,
                        ev.timestamp,
                        fills_out,
                    );
                }
            }
            EventKind::OrderCancel => {
                if let Some(c) = ev.as_cancel() {
                    let qty_opt = if c.is_full_delete != 0 {
                        None
                    } else {
                        Some(c.canceled_qty)
                    };
                    self.on_historical_cancel(book, c.order_id, qty_opt)?;
                }
            }
            EventKind::OrderExecuted => {
                if let Some(e) = ev.as_executed() {
                    let price_override = if e.has_price != 0 {
                        Some(e.exec_price)
                    } else {
                        None
                    };
                    return self.on_historical_execute(
                        book,
                        e.order_id,
                        e.exec_qty,
                        price_override,
                        ev.timestamp,
                        fills_out,
                    );
                }
            }
            EventKind::OrderReplace => {
                if let Some(r) = ev.as_replace() {
                    return self.on_historical_replace(
                        book,
                        r.orig_order_id,
                        r.new_order_id,
                        r.new_price,
                        r.new_qty,
                        ev.timestamp,
                        fills_out,
                    );
                }
            }
            EventKind::Trade => {
                if let Some(t) = ev.as_trade() {
                    // On ITCH 'P', side is non-directional ('B'); pass None to match resting side by price.
                    return Ok(self.on_historical_trade(
                        None,
                        t.price,
                        t.qty,
                        ev.timestamp,
                        fills_out,
                    ));
                }
            }
            _ => {}
        }

        Ok(0)
    }

    // ======================================================================== =
    // Internal Queue & Fill Mechanics
    // ======================================================================== =

    // The fixed argument list keeps the matching hot path allocation-free and avoids constructing
    // a short-lived context object for each sweep.
    #[allow(clippy::too_many_arguments)]
    fn sweep_opposing_book(
        &mut self,
        book: &LimitOrderBook<'_>,
        strat_id: StrategyOrderId,
        side: Side,
        limit_price: Option<Price>,
        qty_raw: i64,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> (i64, usize) {
        let opp_levels = match side {
            Side::Bid => book.ask_levels(),
            Side::Ask => book.bid_levels(),
        };

        let mut remaining = qty_raw;
        let mut total_filled = 0i64;
        let mut fill_count = 0usize;

        for lvl in opp_levels {
            if remaining <= 0 {
                break;
            }
            if let Some(limit) = limit_price {
                let marketable = match side {
                    Side::Bid => limit >= lvl.price,
                    Side::Ask => limit <= lvl.price,
                };
                if !marketable {
                    break;
                }
            }

            let requested = [Qty::from_raw(remaining)];
            let mut allocated = [Qty::ZERO];
            A::allocate(lvl.total_qty, &requested, lvl.total_qty, &mut allocated);
            let exec_raw = allocated[0].raw();
            if exec_raw <= 0 {
                continue;
            }

            remaining -= exec_raw;
            total_filled += exec_raw;

            let exec_qty = Qty::from_raw(exec_raw);
            let notional = lvl.price.saturating_notional(exec_qty);
            let fee_1e8 =
                self.config
                    .fees
                    .compute_fee_1e8(lvl.price, exec_qty, LiquidityRole::Taker);

            self.metrics.taker_fills += 1;
            self.metrics.taker_volume =
                Qty::from_raw(self.metrics.taker_volume.raw().saturating_add(exec_raw));
            self.metrics.net_fees_1e8 = self.metrics.net_fees_1e8.saturating_add(fee_1e8);

            if fill_count < fills_out.len() {
                fills_out[fill_count] = StrategyFill {
                    strat_order_id: strat_id,
                    ts,
                    exec_price: lvl.price,
                    exec_qty,
                    leaves_qty: Qty::from_raw(remaining),
                    notional,
                    fee_1e8,
                    symbol_id: self.config.symbol_id,
                    side,
                    liquidity: LiquidityRole::Taker,
                    is_complete: (remaining == 0) as u8,
                    _pad: [0u8; 1],
                };
            }
            fill_count += 1;
        }

        (total_filled, fill_count)
    }

    fn lookup_book_level_qty(book: &LimitOrderBook<'_>, side: Side, price: Price) -> i64 {
        let levels = match side {
            Side::Bid => book.bid_levels(),
            Side::Ask => book.ask_levels(),
        };
        let is_bid = side == Side::Bid;
        match levels.binary_search_by(|lvl| {
            if is_bid {
                price.cmp(&lvl.price)
            } else {
                lvl.price.cmp(&price)
            }
        }) {
            Ok(pos) => levels[pos].total_qty.raw(),
            Err(_) => 0,
        }
    }

    #[inline]
    fn available_cross_qty(&self, book: &LimitOrderBook<'_>, side: Side, limit: Price) -> i64 {
        let levels = match side {
            Side::Bid => book.ask_levels(),
            Side::Ask => book.bid_levels(),
        };
        levels
            .iter()
            .take_while(|level| match side {
                Side::Bid => level.price <= limit,
                Side::Ask => level.price >= limit,
            })
            .fold(0i64, |sum, level| sum.saturating_add(level.total_qty.raw()))
    }

    fn sum_resting_synth_qty_and_add_behind(
        &mut self,
        side: Side,
        price: Price,
        new_order_leaves: i64,
    ) -> i64 {
        let mut earlier_sum = 0i64;
        let mut cur = self.active_head;
        while cur != NO_INDEX {
            let next = {
                let s = self
                    .synth_slab
                    .get_mut(cur)
                    .expect("active synth node must exist");
                if s.side == side && s.price == price {
                    earlier_sum = earlier_sum.saturating_add(s.leaves_qty.raw());
                    s.qty_behind =
                        Qty::from_raw(s.qty_behind.raw().saturating_add(new_order_leaves));
                }
                s.next_active
            };
            cur = next;
        }
        earlier_sum
    }

    fn adjust_peer_synth_orders_on_cancel(&mut self, canceled: &SyntheticOrder) {
        let dec = canceled.leaves_qty.raw();
        if dec <= 0 {
            return;
        }
        let mut cur = self.active_head;
        while cur != NO_INDEX {
            let next = {
                let s = self
                    .synth_slab
                    .get_mut(cur)
                    .expect("active synth node must exist");
                if s.side == canceled.side && s.price == canceled.price {
                    if s.insert_synth_seq > canceled.insert_synth_seq {
                        s.qty_ahead = Qty::from_raw(s.qty_ahead.raw().saturating_sub(dec));
                    } else {
                        s.qty_behind = Qty::from_raw(s.qty_behind.raw().saturating_sub(dec));
                    }
                }
                s.next_active
            };
            cur = next;
        }
    }

    fn apply_historical_cancel_to_synth(
        &mut self,
        side: Side,
        price: Price,
        reduced_raw: i64,
        hist_entry_ts: TimestampNs,
        hist_seq: Option<u64>,
    ) {
        if reduced_raw <= 0 {
            return;
        }
        let mode = self.config.fill_mode;
        let mut cur = self.active_head;

        while cur != NO_INDEX {
            let next = {
                let s = self
                    .synth_slab
                    .get_mut(cur)
                    .expect("active synth node must exist");
                if s.side == side && s.price == price {
                    let ahead = s.qty_ahead.raw();
                    let behind = s.qty_behind.raw();

                    let dec_ahead = match mode {
                        FillMode::Optimistic => reduced_raw.min(ahead),
                        FillMode::Conservative => {
                            let dec_behind = reduced_raw.min(behind);
                            (reduced_raw - dec_behind).min(ahead)
                        }
                        FillMode::ExactFifo => {
                            if s.has_exact_anchor != 0 {
                                let is_ahead = match hist_seq {
                                    Some(hseq) => hseq <= s.insert_hist_seq,
                                    None => hist_entry_ts <= s.insert_ts,
                                };
                                if is_ahead {
                                    reduced_raw.min(ahead)
                                } else {
                                    0
                                }
                            } else {
                                proportional_cancel_ahead(reduced_raw, ahead, behind)
                            }
                        }
                    };

                    let dec_behind = reduced_raw - dec_ahead;
                    s.qty_ahead = Qty::from_raw(ahead - dec_ahead);
                    s.qty_behind = Qty::from_raw(behind.saturating_sub(dec_behind));
                }
                s.next_active
            };
            cur = next;
        }
    }
    fn apply_lit_execution_at_level(
        &mut self,
        resting_side: Side,
        exec_price: Price,
        exec_raw: i64,
        ts: TimestampNs,
        fills_out: &mut [StrategyFill],
    ) -> usize {
        if exec_raw <= 0 {
            return 0;
        }

        let mut emitted = 0usize;
        let mut cur = self.active_head;

        while cur != NO_INDEX {
            let (next, side, s_price) = {
                let s = self
                    .synth_slab
                    .get(cur)
                    .expect("active synth node must exist");
                (s.next_active, s.side, s.price)
            };

            if side != resting_side {
                cur = next;
                continue;
            }

            let is_at_price = s_price == exec_price;
            let is_through = match side {
                Side::Bid => exec_price < s_price,
                Side::Ask => exec_price > s_price,
            };

            if !is_at_price && !is_through {
                cur = next;
                continue;
            }

            let fill_opt = self.apply_lit_exec_to_order(cur, exec_raw, is_through, ts);
            if let Some(fill) = fill_opt {
                if emitted < fills_out.len() {
                    fills_out[emitted] = fill;
                }
                emitted += 1;
                if fill.is_complete != 0 {
                    self.remove_synth_order_by_index(cur);
                }
            }

            cur = next;
        }

        emitted
    }

    fn apply_lit_exec_to_order(
        &mut self,
        slot_idx: SlabIndex,
        exec_raw: i64,
        is_through: bool,
        ts: TimestampNs,
    ) -> Option<StrategyFill> {
        let mode = self.config.fill_mode;
        let prob_bps = match mode {
            FillMode::Optimistic => self.config.prob_bounds.optimistic_bps,
            FillMode::ExactFifo => self.config.prob_bounds.exact_fifo_bps,
            FillMode::Conservative => self.config.prob_bounds.conservative_bps,
        };

        let s = self
            .synth_slab
            .get_mut(slot_idx)
            .expect("slot_idx must be occupied");

        let mut rem = exec_raw;

        // If trade printed strictly through our resting limit price:
        // Optimistic/ExactFifo clear our remaining queue ahead; Conservative still depletes queue ahead first.
        if is_through && !matches!(mode, FillMode::Conservative) {
            s.qty_ahead = Qty::ZERO;
            s.hidden_qty_ahead = Qty::ZERO;
        } else {
            // In Conservative mode, hidden iceberg reserve also consumes incoming flow ahead of us.
            if matches!(mode, FillMode::Conservative) && s.hidden_qty_ahead.raw() > 0 {
                let take_hidden = rem.min(s.hidden_qty_ahead.raw());
                s.hidden_qty_ahead = Qty::from_raw(s.hidden_qty_ahead.raw() - take_hidden);
                rem -= take_hidden;
            }

            // Deplete visible `qty_ahead` strictly before filling our synthetic order.
            let take_ahead = rem.min(s.qty_ahead.raw());
            s.qty_ahead = Qty::from_raw(s.qty_ahead.raw() - take_ahead);
            rem -= take_ahead;
        }

        if rem <= 0 {
            return None;
        }

        let raw_fill = rem.min(s.leaves_qty.raw());
        let fill_raw = scale_by_bps(raw_fill, prob_bps);
        let overflow_to_behind = rem - fill_raw;
        if overflow_to_behind > 0 {
            s.qty_behind = Qty::from_raw(s.qty_behind.raw().saturating_sub(overflow_to_behind));
        }

        if fill_raw <= 0 {
            return None;
        }

        let fill_qty = Qty::from_raw(fill_raw);
        let exec_price = s.price; // Resting maker order always fills at its limit price.
        let notional = exec_price.saturating_notional(fill_qty);
        let fee_1e8 = self
            .config
            .fees
            .compute_fee_1e8(exec_price, fill_qty, LiquidityRole::Maker);

        s.leaves_qty = Qty::from_raw(s.leaves_qty.raw() - fill_raw);
        s.filled_qty = Qty::from_raw(s.filled_qty.raw().saturating_add(fill_raw));
        s.cumulative_fees_1e8 = s.cumulative_fees_1e8.saturating_add(fee_1e8);
        let is_complete = s.leaves_qty.raw() == 0;
        s.status = if is_complete {
            SynthOrderStatus::Filled
        } else {
            SynthOrderStatus::PartiallyFilled
        };
        let fill = StrategyFill {
            strat_order_id: s.strat_order_id,
            ts,
            exec_price,
            exec_qty: fill_qty,
            leaves_qty: s.leaves_qty,
            notional,
            fee_1e8,
            symbol_id: s.symbol_id,
            side: s.side,
            liquidity: LiquidityRole::Maker,
            is_complete: is_complete as u8,
            _pad: [0u8; 1],
        };

        self.metrics.maker_fills += 1;
        self.metrics.maker_volume =
            Qty::from_raw(self.metrics.maker_volume.raw().saturating_add(fill_raw));
        self.metrics.net_fees_1e8 = self.metrics.net_fees_1e8.saturating_add(fee_1e8);

        Some(fill)
    }

    fn apply_p_trade_to_order(
        &mut self,
        slot_idx: SlabIndex,
        trade_raw: i64,
        is_through: bool,
        ts: TimestampNs,
    ) -> Option<StrategyFill> {
        let mode = self.config.fill_mode;
        let s = self
            .synth_slab
            .get_mut(slot_idx)
            .expect("slot_idx must be occupied");

        // In Conservative mode, non-displayed 'P' trades at-price only deplete hidden reserve
        // and never advance lit queue or fill our resting lit order.
        if matches!(mode, FillMode::Conservative) && !is_through {
            let take_hidden = trade_raw.min(s.hidden_qty_ahead.raw());
            s.hidden_qty_ahead = Qty::from_raw(s.hidden_qty_ahead.raw() - take_hidden);
            return None;
        }
        let mut rem = trade_raw;

        // In ExactFifo and Conservative(through), hidden reserve absorbs 'P' flow before lit queue.
        if !matches!(mode, FillMode::Optimistic) && s.hidden_qty_ahead.raw() > 0 {
            let take_hidden = rem.min(s.hidden_qty_ahead.raw());
            s.hidden_qty_ahead = Qty::from_raw(s.hidden_qty_ahead.raw() - take_hidden);
            rem -= take_hidden;
            if rem <= 0 {
                return None;
            }
        }

        if is_through && !matches!(mode, FillMode::Conservative) {
            s.qty_ahead = Qty::ZERO;
        } else {
            let take_ahead = rem.min(s.qty_ahead.raw());
            s.qty_ahead = Qty::from_raw(s.qty_ahead.raw() - take_ahead);
            rem -= take_ahead;
        }

        if rem <= 0 {
            return None;
        }

        let prob_bps = match mode {
            FillMode::Optimistic => self.config.prob_bounds.optimistic_bps,
            FillMode::ExactFifo => self.config.prob_bounds.exact_fifo_p_trade_bps,
            FillMode::Conservative => self.config.prob_bounds.conservative_bps,
        };

        let raw_fill = rem.min(s.leaves_qty.raw());
        let fill_raw = scale_by_bps(raw_fill, prob_bps);
        let overflow = rem - fill_raw;
        if overflow > 0 {
            s.qty_behind = Qty::from_raw(s.qty_behind.raw().saturating_sub(overflow));
        }

        if fill_raw <= 0 {
            return None;
        }

        let fill_qty = Qty::from_raw(fill_raw);
        let exec_price = s.price;
        let notional = exec_price.saturating_notional(fill_qty);
        let fee_1e8 = self
            .config
            .fees
            .compute_fee_1e8(exec_price, fill_qty, LiquidityRole::Maker);

        s.leaves_qty = Qty::from_raw(s.leaves_qty.raw() - fill_raw);
        s.filled_qty = Qty::from_raw(s.filled_qty.raw().saturating_add(fill_raw));
        s.cumulative_fees_1e8 = s.cumulative_fees_1e8.saturating_add(fee_1e8);
        let is_complete = s.leaves_qty.raw() == 0;
        s.status = if is_complete {
            SynthOrderStatus::Filled
        } else {
            SynthOrderStatus::PartiallyFilled
        };

        let fill = StrategyFill {
            strat_order_id: s.strat_order_id,
            ts,
            exec_price,
            exec_qty: fill_qty,
            leaves_qty: s.leaves_qty,
            notional,
            fee_1e8,
            symbol_id: s.symbol_id,
            side: s.side,
            liquidity: LiquidityRole::Maker,
            is_complete: is_complete as u8,
            _pad: [0u8; 1],
        };

        self.metrics.maker_fills += 1;
        self.metrics.maker_volume =
            Qty::from_raw(self.metrics.maker_volume.raw().saturating_add(fill_raw));
        self.metrics.net_fees_1e8 = self.metrics.net_fees_1e8.saturating_add(fee_1e8);

        Some(fill)
    }

    fn remove_synth_order_by_index(&mut self, idx: SlabIndex) {
        let node = *self
            .synth_slab
            .get(idx)
            .expect("synth slot must be occupied");
        if node.prev_active != NO_INDEX {
            let prev = self
                .synth_slab
                .get_mut(node.prev_active)
                .expect("prev_active must exist");
            prev.next_active = node.next_active;
        } else {
            self.active_head = node.next_active;
        }

        if node.next_active != NO_INDEX {
            let next = self
                .synth_slab
                .get_mut(node.next_active)
                .expect("next_active must exist");
            next.prev_active = node.prev_active;
        } else {
            self.active_tail = node.prev_active;
        }

        let removed_map = self.synth_map.remove(node.strat_order_id.0);
        debug_assert_eq!(removed_map, Some(idx));
        self.synth_slab
            .free(idx)
            .expect("synth slot must be freeable");
    }

    /// Structural audit verifying intrusive active list, map/slab parity, and non-negative queue counters.
    pub fn verify_invariants(&self) {
        assert_eq!(self.synth_slab.len() as usize, self.synth_map.len());
        let mut count = 0u32;
        let mut cur = self.active_head;
        let mut prev = NO_INDEX;

        while cur != NO_INDEX {
            let s = self
                .synth_slab
                .get(cur)
                .expect("active synth slot must be occupied");
            assert_eq!(s.prev_active, prev);
            assert_eq!(self.synth_map.get(s.strat_order_id.0), Some(cur));
            assert!(s.leaves_qty.raw() > 0);
            assert!(s.qty_ahead.raw() >= 0);
            assert!(s.qty_behind.raw() >= 0);
            assert!(s.hidden_qty_ahead.raw() >= 0);
            assert_eq!(s.orig_qty.raw(), s.leaves_qty.raw() + s.filled_qty.raw());
            prev = cur;
            cur = s.next_active;
            count += 1;
        }

        assert_eq!(prev, self.active_tail);
        assert_eq!(count, self.synth_slab.len());
    }
}

impl<'arena> MatchingSimulator<'arena, PriceTime> {
    /// Constructs the default strict price-time simulator.
    pub fn new_in(arena: &'arena ArenaMemory, config: SimConfig) -> Result<Self, SimError> {
        Self::new_in_with_policy(arena, config)
    }
}
