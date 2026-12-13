#![deny(unsafe_code, clippy::float_arithmetic, clippy::float_cmp)]

use core_types::{Price, Qty, Side, TimestampNs};

/// Fixed-point and rate limits applied before an order enters the execution path.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RiskLimits {
    pub max_order_qty: Qty,
    pub max_order_notional: i128,
    pub max_abs_position: Qty,
    pub max_messages_per_window: u32,
    pub window_ns: u64,
    pub max_otr_num: u32,
    pub max_otr_den: u32,
}

impl Default for RiskLimits {
    fn default() -> Self {
        Self {
            max_order_qty: Qty::from_raw(i64::MAX),
            max_order_notional: i128::MAX,
            max_abs_position: Qty::from_raw(i64::MAX),
            max_messages_per_window: u32::MAX,
            window_ns: 1_000_000,
            max_otr_num: u32::MAX,
            max_otr_den: 1,
        }
    }
}

/// Stable rejection discriminant for risk decisions.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RejectReason {
    None = 0,
    KillSwitch = 1,
    Quantity = 2,
    Notional = 3,
    MessageRate = 4,
    Otr = 5,
    Exposure = 6,
    SelfTrade = 7,
}

/// Order intent evaluated by [`RiskGuard`].
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OrderIntent {
    pub timestamp: TimestampNs,
    pub order_id: u64,
    pub price: Price,
    pub qty: Qty,
    pub side: Side,
    pub symbol_id: u32,
}

/// Result of the inline risk evaluation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RiskDecision {
    pub accepted: bool,
    pub reason: RejectReason,
}

/// Fixed-capacity inline pre-trade risk gate. `N` is the message-window capacity and must be
/// chosen during compile time; the gate never allocates while evaluating an intent.
pub struct RiskGuard<const N: usize> {
    limits: RiskLimits,
    message_times: [TimestampNs; N],
    message_count: usize,
    next: usize,
    position: Qty,
    executed: u64,
    submitted: u64,
    rejected_or_unexecuted: u64,
    killed: bool,
    resting: [Option<(u64, Side, Price)>; N],
    resting_count: usize,
}

impl<const N: usize> RiskGuard<N> {
    pub const fn new(limits: RiskLimits) -> Self {
        Self {
            limits,
            message_times: [TimestampNs::ZERO; N],
            message_count: 0,
            next: 0,
            position: Qty::ZERO,
            executed: 0,
            submitted: 0,
            rejected_or_unexecuted: 0,
            killed: false,
            resting: [None; N],
            resting_count: 0,
        }
    }
    #[must_use]
    pub const fn position(&self) -> Qty {
        self.position
    }
    #[must_use]
    pub const fn is_killed(&self) -> bool {
        self.killed
    }
    pub fn trip_kill_switch(&mut self) {
        self.killed = true;
    }
    pub fn reset_kill_switch(&mut self) {
        self.killed = false;
    }
    pub fn record_fill(&mut self, side: Side, qty: Qty) {
        let signed = match side {
            Side::Bid => qty.raw(),
            Side::Ask => qty.raw().saturating_neg(),
        };
        self.position = Qty::from_raw(self.position.raw().saturating_add(signed));
        self.executed = self.executed.saturating_add(1);
    }

    /// Records a fill and removes the order from STP tracking when its leaves reach zero.
    pub fn record_fill_for_order(&mut self, order_id: u64, side: Side, qty: Qty, complete: bool) {
        self.record_fill(side, qty);
        if complete {
            self.cancel_order(order_id);
        }
    }
    pub fn cancel_order(&mut self, order_id: u64) {
        for slot in &mut self.resting {
            if slot.map(|entry| entry.0) == Some(order_id) {
                *slot = None;
                self.resting_count = self.resting_count.saturating_sub(1);
                break;
            }
        }
    }
    pub fn resting_order_ids(&self, out: &mut [u64]) -> usize {
        let mut count = 0;
        for entry in self.resting.iter().flatten() {
            if count == out.len() {
                break;
            }
            out[count] = entry.0;
            count += 1;
        }
        count
    }
    pub fn record_non_fill(&mut self) {
        self.rejected_or_unexecuted = self.rejected_or_unexecuted.saturating_add(1);
    }

    pub fn check_and_register(&mut self, intent: OrderIntent) -> RiskDecision {
        if self.killed {
            return RiskDecision {
                accepted: false,
                reason: RejectReason::KillSwitch,
            };
        }
        if intent.qty.raw() <= 0 || intent.qty.raw() > self.limits.max_order_qty.raw() {
            return self.reject(RejectReason::Quantity);
        }
        let notional = intent.price.notional_i128(intent.qty).abs();
        if notional > self.limits.max_order_notional {
            return self.reject(RejectReason::Notional);
        }
        self.expire(intent.timestamp);
        if N > 0
            && (self.message_count == N
                || self.message_count as u32 >= self.limits.max_messages_per_window)
        {
            return self.reject(RejectReason::MessageRate);
        }
        if self.limits.max_otr_den > 0
            && self.executed > 0
            && self
                .submitted
                .saturating_add(1)
                .saturating_mul(self.limits.max_otr_den as u64)
                > self.executed.saturating_mul(self.limits.max_otr_num as u64)
        {
            return self.reject(RejectReason::Otr);
        }
        let projected = match intent.side {
            Side::Bid => self.position.raw().saturating_add(intent.qty.raw()),
            Side::Ask => self.position.raw().saturating_sub(intent.qty.raw()),
        };
        if projected.unsigned_abs() > self.limits.max_abs_position.raw().unsigned_abs() {
            return self.reject(RejectReason::Exposure);
        }
        for resting in self.resting.iter().flatten() {
            if resting.1 != intent.side && resting.2 == intent.price {
                return self.reject(RejectReason::SelfTrade);
            }
        }
        if N > 0 {
            self.message_times[self.next] = intent.timestamp;
            self.next = (self.next + 1) % N;
            self.message_count += 1;
            if self.resting_count < N {
                if let Some(index) = self.resting.iter().position(Option::is_none) {
                    self.resting[index] = Some((intent.order_id, intent.side, intent.price));
                }
                self.resting_count += 1;
            }
        }
        self.submitted = self.submitted.saturating_add(1);
        RiskDecision {
            accepted: true,
            reason: RejectReason::None,
        }
    }

    fn expire(&mut self, now: TimestampNs) {
        if self.limits.window_ns == 0 {
            return;
        }
        let mut kept = 0;
        for i in 0..self.message_count {
            let idx = (self.next + N - self.message_count + i) % N;
            if now.saturating_sub(self.message_times[idx]) <= self.limits.window_ns {
                self.message_times[kept] = self.message_times[idx];
                kept += 1;
            }
        }
        self.message_count = kept;
        self.next = kept % N.max(1);
    }
    fn reject(&mut self, reason: RejectReason) -> RiskDecision {
        self.record_non_fill();
        RiskDecision {
            accepted: false,
            reason,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn checks_fixed_point_limits_and_kill_switch() {
        let limits = RiskLimits {
            max_order_qty: Qty::from_whole(2).unwrap(),
            max_order_notional: 250 * 100_000_000,
            max_abs_position: Qty::from_whole(3).unwrap(),
            max_messages_per_window: 4,
            window_ns: 1_000,
            max_otr_num: u32::MAX,
            max_otr_den: 1,
        };
        let mut g = RiskGuard::<8>::new(limits);
        let i = |id, qty| OrderIntent {
            timestamp: TimestampNs(1),
            order_id: id,
            price: Price::from_whole(100).unwrap(),
            qty: Qty::from_whole(qty).unwrap(),
            side: Side::Bid,
            symbol_id: 1,
        };
        assert!(g.check_and_register(i(1, 1)).accepted);
        assert_eq!(g.check_and_register(i(2, 3)).reason, RejectReason::Quantity);
        g.trip_kill_switch();
        assert_eq!(
            g.check_and_register(i(3, 1)).reason,
            RejectReason::KillSwitch
        );
    }

    #[test]
    fn completed_fills_release_stp_slot_for_reuse() {
        let limits = RiskLimits {
            max_order_qty: Qty::from_whole(10).unwrap(),
            max_order_notional: i128::MAX,
            max_abs_position: Qty::from_whole(100).unwrap(),
            max_messages_per_window: 100,
            window_ns: 1_000,
            ..RiskLimits::default()
        };
        let mut guard = RiskGuard::<1>::new(limits);
        let bid = OrderIntent {
            timestamp: TimestampNs(1),
            order_id: 1,
            price: Price::from_whole(100).unwrap(),
            qty: Qty::from_whole(1).unwrap(),
            side: Side::Bid,
            symbol_id: 1,
        };
        assert!(guard.check_and_register(bid).accepted);
        guard.record_fill_for_order(1, Side::Bid, bid.qty, true);
        let ask = OrderIntent {
            timestamp: TimestampNs(2_001),
            side: Side::Ask,
            order_id: 2,
            ..bid
        };
        assert!(guard.check_and_register(ask).accepted);
    }
}
