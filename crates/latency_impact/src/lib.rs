#![deny(unsafe_op_in_unsafe_fn, clippy::float_arithmetic, clippy::float_cmp)]

pub mod impact;
pub mod latency;
pub mod prng;
pub mod scheduler;

pub use impact::{AlmgrenChrissConfig, AlmgrenChrissModel, ImpactSnapshot, TempImpactLaw};
pub use latency::{
    DualLegLatencyModel, LatencyLeg, LatencyProfile, LatencySample, TraceReplayMode,
};
pub use prng::{exp_1e8, isqrt_u128, sqrt_1e8, Xoroshiro256StarStar};
pub use scheduler::{EventScheduler, ScheduledEvent, ScheduledKind};

use core_types::{DeterministicClock, Price, Qty, Side, SymbolId, TimestampNs};
use matching_sim::{
    MatchingSimulator, OrderSubmitOutcome, SimError, StrategyFill, StrategyOrderId,
    SynthOrderStatus, TimeInForce,
};
use mem_infra::{ArenaMemory, MemError};
use order_book::LimitOrderBook;

/// Deterministic execution outcome emitted when a scheduled strategy command arrives at the exchange.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum GatewayEventOutcome {
    /// Inbound market-data event became visible to the strategy after `feed_latency_ns`.
    FeedDelivered {
        origin_ts: TimestampNs,
        delivery_ts: TimestampNs,
        feed_seq: u64,
    },
    /// Outbound limit or market order reached the matching engine after `order_latency_ns`.
    OrderProcessed {
        outcome: OrderSubmitOutcome,
        arrival_ts: TimestampNs,
        impact: ImpactSnapshot,
    },
    /// Outbound cancel arrived before the order filled and succeeded.
    CancelAccepted {
        strat_order_id: StrategyOrderId,
        arrival_ts: TimestampNs,
    },
    /// Race condition: order was already filled (or previously canceled) before the cancel arrived.
    CancelRejected {
        strat_order_id: StrategyOrderId,
        arrival_ts: TimestampNs,
    },
    /// Inbound execution/cancel ack reached the strategy after `feed_latency_ns`.
    ExecReportDelivered {
        strat_order_id: StrategyOrderId,
        delivery_ts: TimestampNs,
    },
}

/// Deterministic dual-leg latency & market-impact gateway bridging strategy commands and `MatchingSimulator`.
pub struct LatencyGateway<'arena, 'trace> {
    symbol_id: SymbolId,
    clock: DeterministicClock,
    latency: DualLegLatencyModel<'trace>,
    scheduler: EventScheduler<'arena>,
    impact: AlmgrenChrissModel,
    cancel_reject_count: u64,
    stale_ioc_miss_count: u64,
}

impl<'arena, 'trace> LatencyGateway<'arena, 'trace> {
    pub fn new_in(
        arena: &'arena ArenaMemory,
        symbol_id: SymbolId,
        scheduler_capacity: usize,
        latency: DualLegLatencyModel<'trace>,
        impact_config: AlmgrenChrissConfig,
    ) -> Result<Self, MemError> {
        let scheduler = EventScheduler::new_in(arena, scheduler_capacity)?;
        Ok(Self {
            symbol_id,
            clock: DeterministicClock::new(),
            latency,
            scheduler,
            impact: AlmgrenChrissModel::new(impact_config),
            cancel_reject_count: 0,
            stale_ioc_miss_count: 0,
        })
    }

    #[inline]
    #[must_use]
    pub const fn clock(&self) -> &DeterministicClock {
        &self.clock
    }

    #[inline]
    #[must_use]
    pub const fn impact(&self) -> &AlmgrenChrissModel {
        &self.impact
    }

    #[inline]
    #[must_use]
    pub fn impact_mut(&mut self) -> &mut AlmgrenChrissModel {
        &mut self.impact
    }

    #[inline]
    #[must_use]
    pub const fn latency(&self) -> &DualLegLatencyModel<'trace> {
        &self.latency
    }

    #[inline]
    #[must_use]
    pub const fn pending_events(&self) -> usize {
        self.scheduler.len()
    }

    #[inline]
    #[must_use]
    pub const fn cancel_reject_count(&self) -> u64 {
        self.cancel_reject_count
    }

    #[inline]
    #[must_use]
    pub const fn stale_ioc_miss_count(&self) -> u64 {
        self.stale_ioc_miss_count
    }

    /// Schedules an inbound market-data packet emitted by the exchange at `exchange_ts`
    /// to become visible to the strategy at `exchange_ts + feed_latency_ns`.
    pub fn enqueue_feed_event(
        &mut self,
        exchange_ts: TimestampNs,
        feed_seq: u64,
    ) -> Result<LatencySample, MemError> {
        let sample = self.latency.sample_feed(exchange_ts);
        self.scheduler.schedule(ScheduledEvent {
            delivery_ts: sample.delivery_ts,
            origin_ts: exchange_ts,
            seq_tiebreak: 0,
            order_id: 0,
            price: Price::ZERO,
            qty: Qty::ZERO,
            aux_u64: feed_seq,
            symbol_id: self.symbol_id,
            kind: ScheduledKind::FeedArrival,
            side: Side::Bid,
            tif: TimeInForce::Gtc,
            flags: 0,
        })?;
        Ok(sample)
    }

    /// Schedules an outbound strategy limit order emitted at `strategy_ts` to arrive at the
    /// matching engine at `strategy_ts + order_latency_ns`.
    #[allow(clippy::too_many_arguments)]
    pub fn enqueue_limit_order(
        &mut self,
        strategy_ts: TimestampNs,
        strat_id: StrategyOrderId,
        side: Side,
        price: Price,
        qty: Qty,
        tif: TimeInForce,
    ) -> Result<LatencySample, MemError> {
        let sample = self.latency.sample_order(strategy_ts);
        self.scheduler.schedule(ScheduledEvent {
            delivery_ts: sample.delivery_ts,
            origin_ts: strategy_ts,
            seq_tiebreak: 0,
            order_id: strat_id.0,
            price,
            qty,
            aux_u64: 0,
            symbol_id: self.symbol_id,
            kind: ScheduledKind::SubmitLimit,
            side,
            tif,
            flags: 0,
        })?;
        Ok(sample)
    }

    /// Schedules an outbound strategy market order emitted at `strategy_ts`.
    pub fn enqueue_market_order(
        &mut self,
        strategy_ts: TimestampNs,
        strat_id: StrategyOrderId,
        side: Side,
        qty: Qty,
    ) -> Result<LatencySample, MemError> {
        let sample = self.latency.sample_order(strategy_ts);
        self.scheduler.schedule(ScheduledEvent {
            delivery_ts: sample.delivery_ts,
            origin_ts: strategy_ts,
            seq_tiebreak: 0,
            order_id: strat_id.0,
            price: Price::ZERO,
            qty,
            aux_u64: 0,
            symbol_id: self.symbol_id,
            kind: ScheduledKind::SubmitMarket,
            side,
            tif: TimeInForce::Ioc,
            flags: 0,
        })?;
        Ok(sample)
    }

    /// Schedules an outbound strategy cancel emitted at `strategy_ts`.
    pub fn enqueue_cancel(
        &mut self,
        strategy_ts: TimestampNs,
        strat_id: StrategyOrderId,
    ) -> Result<LatencySample, MemError> {
        let sample = self.latency.sample_order(strategy_ts);
        self.scheduler.schedule(ScheduledEvent {
            delivery_ts: sample.delivery_ts,
            origin_ts: strategy_ts,
            seq_tiebreak: 0,
            order_id: strat_id.0,
            price: Price::ZERO,
            qty: Qty::ZERO,
            aux_u64: 0,
            symbol_id: self.symbol_id,
            kind: ScheduledKind::CancelOrder,
            side: Side::Bid,
            tif: TimeInForce::Gtc,
            flags: 0,
        })?;
        Ok(sample)
    }

    /// Schedules an outbound strategy modify emitted at `strategy_ts`.
    pub fn enqueue_modify(
        &mut self,
        strategy_ts: TimestampNs,
        strat_id: StrategyOrderId,
        new_price: Price,
        new_qty: Qty,
    ) -> Result<LatencySample, MemError> {
        let sample = self.latency.sample_order(strategy_ts);
        self.scheduler.schedule(ScheduledEvent {
            delivery_ts: sample.delivery_ts,
            origin_ts: strategy_ts,
            seq_tiebreak: 0,
            order_id: strat_id.0,
            price: new_price,
            qty: new_qty,
            aux_u64: 0,
            symbol_id: self.symbol_id,
            kind: ScheduledKind::ModifyOrder,
            side: Side::Bid,
            tif: TimeInForce::Gtc,
            flags: 0,
        })?;
        Ok(sample)
    }

    /// Computes raw historical mid-price from `book` and applies Almgren-Chriss impact shift.
    #[must_use]
    pub fn synthetic_mid(&self, book: &LimitOrderBook<'_>, ts: TimestampNs) -> Option<Price> {
        let raw_mid = Self::raw_mid_price(book)?;
        Some(self.impact.synthetic_mid_price(raw_mid, ts))
    }

    /// Processes all scheduled events with `delivery_ts <= horizon_ts` in exact `(delivery_ts, seq)` order,
    /// invoking `on_outcome` for each processed event (zero heap allocations).
    pub fn drain_due<F>(
        &mut self,
        horizon_ts: TimestampNs,
        book: &LimitOrderBook<'_>,
        sim: &mut MatchingSimulator<'_>,
        fills_scratch: &mut [StrategyFill],
        mut on_outcome: F,
    ) -> Result<usize, SimError>
    where
        F: FnMut(GatewayEventOutcome, &[StrategyFill]),
    {
        let mut processed = 0usize;

        while let Some(ev) = self.scheduler.pop_due(horizon_ts) {
            let _ = self.clock.advance_clamped(ev.delivery_ts);
            self.impact.advance_time(ev.delivery_ts);

            match ev.kind {
                ScheduledKind::FeedArrival => {
                    on_outcome(
                        GatewayEventOutcome::FeedDelivered {
                            origin_ts: ev.origin_ts,
                            delivery_ts: ev.delivery_ts,
                            feed_seq: ev.aux_u64,
                        },
                        &[],
                    );
                }
                ScheduledKind::SubmitLimit => {
                    let eff_qty = self.apply_depletion_cap(book, ev.side, ev.qty, ev.tif);
                    let outcome = if eff_qty.raw() > 0 {
                        sim.submit_limit_order(
                            book,
                            StrategyOrderId(ev.order_id),
                            ev.side,
                            ev.price,
                            eff_qty,
                            ev.tif,
                            ev.delivery_ts,
                            fills_scratch,
                        )?
                    } else {
                        OrderSubmitOutcome {
                            strat_order_id: StrategyOrderId(ev.order_id),
                            status: SynthOrderStatus::Canceled,
                            filled_qty: Qty::ZERO,
                            leaves_qty: Qty::ZERO,
                            fill_count: 0,
                            initial_qty_ahead: Qty::ZERO,
                            initial_hidden_ahead: Qty::ZERO,
                        }
                    };

                    if ev.tif == TimeInForce::Ioc && outcome.filled_qty.raw() == 0 {
                        self.stale_ioc_miss_count += 1;
                    }

                    let fill_n = outcome.fill_count.min(fills_scratch.len());
                    let impact = self.apply_impact_for_fills(
                        book,
                        ev.delivery_ts,
                        ev.side,
                        &mut fills_scratch[..fill_n],
                    );

                    on_outcome(
                        GatewayEventOutcome::OrderProcessed {
                            outcome,
                            arrival_ts: ev.delivery_ts,
                            impact,
                        },
                        &fills_scratch[..fill_n],
                    );
                }
                ScheduledKind::SubmitMarket => {
                    let eff_qty = self.apply_depletion_cap(book, ev.side, ev.qty, TimeInForce::Ioc);
                    let outcome = if eff_qty.raw() > 0 {
                        sim.submit_market_order(
                            book,
                            StrategyOrderId(ev.order_id),
                            ev.side,
                            eff_qty,
                            ev.delivery_ts,
                            fills_scratch,
                        )?
                    } else {
                        OrderSubmitOutcome {
                            strat_order_id: StrategyOrderId(ev.order_id),
                            status: SynthOrderStatus::Canceled,
                            filled_qty: Qty::ZERO,
                            leaves_qty: ev.qty,
                            fill_count: 0,
                            initial_qty_ahead: Qty::ZERO,
                            initial_hidden_ahead: Qty::ZERO,
                        }
                    };

                    let fill_n = outcome.fill_count.min(fills_scratch.len());
                    let impact = self.apply_impact_for_fills(
                        book,
                        ev.delivery_ts,
                        ev.side,
                        &mut fills_scratch[..fill_n],
                    );

                    on_outcome(
                        GatewayEventOutcome::OrderProcessed {
                            outcome,
                            arrival_ts: ev.delivery_ts,
                            impact,
                        },
                        &fills_scratch[..fill_n],
                    );
                }
                ScheduledKind::CancelOrder => {
                    let sid = StrategyOrderId(ev.order_id);
                    match sim.cancel_strategy_order(sid) {
                        Ok(_) => {
                            on_outcome(
                                GatewayEventOutcome::CancelAccepted {
                                    strat_order_id: sid,
                                    arrival_ts: ev.delivery_ts,
                                },
                                &[],
                            );
                        }
                        Err(SimError::StrategyOrderNotFound(_)) => {
                            self.cancel_reject_count += 1;
                            on_outcome(
                                GatewayEventOutcome::CancelRejected {
                                    strat_order_id: sid,
                                    arrival_ts: ev.delivery_ts,
                                },
                                &[],
                            );
                        }
                        Err(e) => return Err(e),
                    }
                }
                ScheduledKind::ModifyOrder => {
                    let sid = StrategyOrderId(ev.order_id);
                    match sim.modify_strategy_order(
                        book,
                        sid,
                        ev.price,
                        ev.qty,
                        ev.delivery_ts,
                        fills_scratch,
                    ) {
                        Ok(outcome) => {
                            let fill_n = outcome.fill_count.min(fills_scratch.len());
                            let side = fills_scratch.first().map_or(ev.side, |f| f.side);
                            let impact = self.apply_impact_for_fills(
                                book,
                                ev.delivery_ts,
                                side,
                                &mut fills_scratch[..fill_n],
                            );
                            on_outcome(
                                GatewayEventOutcome::OrderProcessed {
                                    outcome,
                                    arrival_ts: ev.delivery_ts,
                                    impact,
                                },
                                &fills_scratch[..fill_n],
                            );
                        }
                        Err(SimError::StrategyOrderNotFound(_)) => {
                            self.cancel_reject_count += 1;
                            on_outcome(
                                GatewayEventOutcome::CancelRejected {
                                    strat_order_id: sid,
                                    arrival_ts: ev.delivery_ts,
                                },
                                &[],
                            );
                        }
                        Err(e) => return Err(e),
                    }
                }
                ScheduledKind::ExecReportArrival => {
                    on_outcome(
                        GatewayEventOutcome::ExecReportDelivered {
                            strat_order_id: StrategyOrderId(ev.order_id),
                            delivery_ts: ev.delivery_ts,
                        },
                        &[],
                    );
                }
            }

            processed += 1;
        }

        Ok(processed)
    }

    fn raw_mid_price(book: &LimitOrderBook<'_>) -> Option<Price> {
        match (book.best_bid(), book.best_ask()) {
            (Some(b), Some(a)) => Some(Price::from_raw(
                ((b.raw() as i128 + a.raw() as i128) / 2) as i64,
            )),
            (Some(b), None) => Some(b),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        }
    }

    /// Applies synthetic opposing-side book depletion to immediate aggressive sweeps when
    /// Almgren-Chriss participation has exceeded the configured threshold.
    fn apply_depletion_cap(
        &self,
        book: &LimitOrderBook<'_>,
        side: Side,
        requested: Qty,
        tif: TimeInForce,
    ) -> Qty {
        if tif != TimeInForce::Ioc {
            return requested;
        }
        let opp_top = match side {
            Side::Bid => book.best_ask_level().map(|l| l.total_qty),
            Side::Ask => book.best_bid_level().map(|l| l.total_qty),
        };
        let Some(raw_top_qty) = opp_top else {
            return requested;
        };
        let eff_top = self.impact.effective_level_qty(raw_top_qty);
        if eff_top.raw() < raw_top_qty.raw() && requested.raw() <= raw_top_qty.raw() {
            Qty::from_raw(requested.raw().min(eff_top.raw()))
        } else {
            requested
        }
    }

    fn apply_impact_for_fills(
        &mut self,
        book: &LimitOrderBook<'_>,
        ts: TimestampNs,
        side: Side,
        fills: &mut [StrategyFill],
    ) -> ImpactSnapshot {
        let mut total_exec = 0i64;
        for f in fills.iter() {
            total_exec = total_exec.saturating_add(f.exec_qty.raw());
        }

        if total_exec <= 0 {
            return self.impact.snapshot(ts);
        }

        let ref_mid = Self::raw_mid_price(book).unwrap_or(fills[0].exec_price);
        let snap = self
            .impact
            .record_strategy_fill(ts, side, Qty::from_raw(total_exec), ref_mid);

        // Shift fill execution prices adversely by the total Almgren-Chriss impact when threshold exceeded.
        if snap.total_shift_1e8 != 0 {
            for f in fills.iter_mut() {
                let shifted = Price::from_raw(
                    f.exec_price
                        .raw()
                        .saturating_add(snap.total_shift_1e8)
                        .max(1),
                );
                f.exec_price = shifted;
                f.notional = shifted.saturating_notional(f.exec_qty);
            }
        }

        snap
    }
}
