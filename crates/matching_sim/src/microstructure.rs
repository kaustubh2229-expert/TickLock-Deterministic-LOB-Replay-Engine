//! Deterministic exchange-rule building blocks used by matching integrations.

use core_types::{Price, Qty, TimestampNs};

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum InstitutionalOrderType {
    Limit = 0,
    Iceberg = 1,
    PrimaryPeg = 2,
    MidpointPeg = 3,
    MarketPeg = 4,
}

#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ExecutionConstraint {
    Gtc = 0,
    Ioc = 1,
    Fok = 2,
    MinQty = 3,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OrderInstructions {
    pub order_type: InstitutionalOrderType,
    pub constraint: ExecutionConstraint,
    pub peak_qty: Qty,
    pub min_qty: Qty,
    pub peg_offset: Price,
}

impl OrderInstructions {
    #[must_use]
    pub const fn can_execute(
        total_available: Qty,
        requested: Qty,
        constraint: ExecutionConstraint,
        min_qty: Qty,
    ) -> bool {
        match constraint {
            ExecutionConstraint::Fok => total_available.raw() >= requested.raw(),
            ExecutionConstraint::MinQty => {
                min_qty.raw() > 0
                    && min_qty.raw() <= requested.raw()
                    && total_available.raw() >= min_qty.raw()
            }
            _ => total_available.raw() > 0,
        }
    }
}

pub trait AllocationPolicy {
    fn allocate(total: Qty, order_qty: &[Qty], available: Qty, out: &mut [Qty]);
}

pub struct PriceTime;
impl AllocationPolicy for PriceTime {
    fn allocate(_total: Qty, order_qty: &[Qty], mut available: Qty, out: &mut [Qty]) {
        for (want, got) in order_qty.iter().zip(out.iter_mut()) {
            let q = want.raw().min(available.raw()).max(0);
            *got = Qty::from_raw(q);
            available = Qty::from_raw(available.raw().saturating_sub(q));
        }
    }
}

pub struct ProRata;
impl AllocationPolicy for ProRata {
    fn allocate(total: Qty, order_qty: &[Qty], available: Qty, out: &mut [Qty]) {
        let total_raw = total.raw().max(0) as i128;
        let available_raw = available.raw().max(0) as i128;
        if total_raw == 0 {
            for x in out.iter_mut() {
                *x = Qty::ZERO;
            }
            return;
        }
        let mut used = 0i64;
        for (want, got) in order_qty.iter().zip(out.iter_mut()) {
            let share = ((available_raw * i128::from(want.raw().max(0))) / total_raw) as i64;
            let q = share.min(want.raw().max(0));
            *got = Qty::from_raw(q);
            used = used.saturating_add(q);
        }
        // Deterministic remainder follows queue order.
        let mut remainder = available.raw().saturating_sub(used);
        for (want, got) in order_qty.iter().zip(out.iter_mut()) {
            if remainder == 0 {
                break;
            }
            let add = remainder.min(want.raw().saturating_sub(got.raw()).max(0));
            *got = Qty::from_raw(got.raw().saturating_add(add));
            remainder -= add;
        }
    }
}

pub struct LeadMarketMaker<const LMM_INDEX: usize>;
impl<const LMM_INDEX: usize> AllocationPolicy for LeadMarketMaker<LMM_INDEX> {
    fn allocate(total: Qty, order_qty: &[Qty], available: Qty, out: &mut [Qty]) {
        ProRata::allocate(total, order_qty, available, out);
        if LMM_INDEX < out.len() {
            let bonus = out[LMM_INDEX]
                .raw()
                .saturating_add(available.raw() / 10)
                .min(order_qty[LMM_INDEX].raw());
            out[LMM_INDEX] = Qty::from_raw(bonus);
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AuctionResult {
    pub price: Price,
    pub matched_qty: Qty,
    pub imbalance: Qty,
}

/// Computes an indicative uncrossing price from paired bid/ask levels. Inputs must be sorted by
/// price; ties choose the price with the greatest matched quantity, then the smallest imbalance,
/// then the lowest price for a stable result.
pub fn indicative_auction(
    bids: &[(Price, Qty)],
    asks: &[(Price, Qty)],
    _at: TimestampNs,
) -> Option<AuctionResult> {
    let mut best: Option<AuctionResult> = None;
    for &(price, _) in bids.iter().chain(asks.iter()) {
        let bid_qty: i128 = bids
            .iter()
            .filter(|&&(p, _)| p.raw() >= price.raw())
            .map(|&(_, q)| i128::from(q.raw()))
            .sum();
        let ask_qty: i128 = asks
            .iter()
            .filter(|&&(p, _)| p.raw() <= price.raw())
            .map(|&(_, q)| i128::from(q.raw()))
            .sum();
        let matched = bid_qty.min(ask_qty).max(0);
        let imbalance = (bid_qty - ask_qty).abs();
        let candidate = AuctionResult {
            price,
            matched_qty: Qty::from_raw(matched.min(i64::MAX as i128) as i64),
            imbalance: Qty::from_raw(imbalance.min(i64::MAX as i128) as i64),
        };
        let better = match best {
            None => true,
            Some(b) => {
                (
                    candidate.matched_qty.raw(),
                    -candidate.imbalance.raw(),
                    -candidate.price.raw(),
                ) > (b.matched_qty.raw(), -b.imbalance.raw(), -b.price.raw())
            }
        };
        if better {
            best = Some(candidate);
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn fifo_and_prorata_are_deterministic() {
        let orders = [Qty::from_whole(3).unwrap(), Qty::from_whole(7).unwrap()];
        let mut out = [Qty::ZERO; 2];
        PriceTime::allocate(
            Qty::from_whole(10).unwrap(),
            &orders,
            Qty::from_whole(5).unwrap(),
            &mut out,
        );
        assert_eq!(out[0], Qty::from_whole(3).unwrap());
        assert_eq!(out[1], Qty::from_whole(2).unwrap());
        ProRata::allocate(
            Qty::from_whole(10).unwrap(),
            &orders,
            Qty::from_whole(5).unwrap(),
            &mut out,
        );
        assert_eq!(
            out[0].raw() + out[1].raw(),
            Qty::from_whole(5).unwrap().raw()
        );
    }
    #[test]
    fn auction_returns_equilibrium() {
        let bids = [(Price::from_whole(101).unwrap(), Qty::from_whole(5).unwrap())];
        let asks = [(Price::from_whole(100).unwrap(), Qty::from_whole(4).unwrap())];
        assert_eq!(
            indicative_auction(&bids, &asks, TimestampNs(1))
                .unwrap()
                .matched_qty,
            Qty::from_whole(4).unwrap()
        );
    }
}
