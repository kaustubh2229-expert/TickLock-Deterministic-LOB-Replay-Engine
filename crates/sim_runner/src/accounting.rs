use crate::sha256::Sha256;
use core_types::{Pnl, Price, Qty, Side, SCALE_FACTOR_I128};
use matching_sim::{LiquidityRole, StrategyFill};

/// Zero-allocation fixed-point (`10^-8`) strategy inventory & PnL ledger.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PositionLedger {
    /// Signed net inventory (`> 0` long, `< 0` short) at `10^-8` scale.
    pub net_position: Qty,
    /// Volume-weighted average entry price of the current open position (`10^-8` scale).
    pub avg_entry_price: Price,
    /// Gross realized trading PnL before fees (`10^-8` scale).
    pub realized_pnl: Pnl,
    /// Cumulative signed fees (`> 0` fee paid, `< 0` maker rebate earned) at `10^-8` scale.
    pub cumulative_fees_1e8: i64,
    pub total_fills: u64,
    pub maker_fills: u64,
    pub taker_fills: u64,
    pub total_volume: Qty,
    pub max_abs_position: Qty,
}

impl PositionLedger {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            net_position: Qty::ZERO,
            avg_entry_price: Price::ZERO,
            realized_pnl: Pnl::ZERO,
            cumulative_fees_1e8: 0,
            total_fills: 0,
            maker_fills: 0,
            taker_fills: 0,
            total_volume: Qty::ZERO,
            max_abs_position: Qty::ZERO,
        }
    }

    /// Updates position, weighted average entry price, realized PnL, and fees from a `StrategyFill`.
    #[inline]
    pub fn on_fill(&mut self, fill: &StrategyFill) {
        let q = fill.exec_qty.raw();
        if q <= 0 {
            return;
        }

        let signed_fill: i64 = match fill.side {
            Side::Bid => q,
            Side::Ask => -q,
        };
        let old_pos = self.net_position.raw();
        let new_pos = old_pos.saturating_add(signed_fill);

        if old_pos == 0 {
            self.avg_entry_price = fill.exec_price;
        } else if (old_pos > 0 && signed_fill > 0) || (old_pos < 0 && signed_fill < 0) {
            // Adding to existing position: weighted average entry in i128.
            let old_abs = (old_pos as i128).abs();
            let add_abs = (signed_fill as i128).abs();
            let num = old_abs * (self.avg_entry_price.raw() as i128)
                + add_abs * (fill.exec_price.raw() as i128);
            let den = old_abs + add_abs;
            self.avg_entry_price = Price::from_raw((num / den) as i64);
        } else {
            // Reducing, closing, or flipping position.
            let old_abs = (old_pos as i128).abs();
            let fill_abs = (signed_fill as i128).abs();
            let closed_abs = old_abs.min(fill_abs);

            let close_side = if old_pos > 0 { Side::Bid } else { Side::Ask };
            let delta = Price::saturating_pnl(
                self.avg_entry_price,
                fill.exec_price,
                Qty::from_raw(closed_abs as i64),
                close_side,
            );
            self.realized_pnl = self.realized_pnl.saturating_add(delta);

            if new_pos == 0 {
                self.avg_entry_price = Price::ZERO;
            } else if (old_pos > 0 && new_pos < 0) || (old_pos < 0 && new_pos > 0) {
                // Position flipped sign: residual opens at fill.exec_price.
                self.avg_entry_price = fill.exec_price;
            }
        }

        self.net_position = Qty::from_raw(new_pos);
        self.cumulative_fees_1e8 = self.cumulative_fees_1e8.saturating_add(fill.fee_1e8);
        self.total_fills += 1;
        match fill.liquidity {
            LiquidityRole::Maker => self.maker_fills += 1,
            LiquidityRole::Taker => self.taker_fills += 1,
        }
        self.total_volume = Qty::from_raw(self.total_volume.raw().saturating_add(q));

        let abs_pos = new_pos.saturating_abs();
        if abs_pos > self.max_abs_position.raw() {
            self.max_abs_position = Qty::from_raw(abs_pos);
        }
    }

    /// Computes unrealized mark-to-market PnL at `mark_price` (`10^-8` scale).
    #[inline]
    #[must_use]
    pub const fn unrealized_pnl(&self, mark_price: Price) -> Pnl {
        let pos = self.net_position.raw();
        if pos == 0 || mark_price.raw() <= 0 {
            return Pnl::ZERO;
        }
        if pos > 0 {
            Price::saturating_pnl(
                self.avg_entry_price,
                mark_price,
                Qty::from_raw(pos),
                Side::Bid,
            )
        } else {
            Price::saturating_pnl(
                self.avg_entry_price,
                mark_price,
                Qty::from_raw(pos.saturating_abs()),
                Side::Ask,
            )
        }
    }

    /// Net realized PnL after fees (`realized_pnl - cumulative_fees_1e8`).
    #[inline]
    #[must_use]
    pub const fn net_realized_pnl(&self) -> Pnl {
        Pnl::from_raw(
            self.realized_pnl
                .raw()
                .saturating_sub(self.cumulative_fees_1e8),
        )
    }

    /// Total mark-to-market net PnL (`realized - fees + unrealized`) at `10^-8` scale.
    #[inline]
    #[must_use]
    pub const fn total_net_pnl(&self, mark_price: Price) -> Pnl {
        let net_real = self.net_realized_pnl().raw();
        let unreal = self.unrealized_pnl(mark_price).raw();
        Pnl::from_raw(net_real.saturating_add(unreal))
    }

    /// Feeds exact ledger state and mark-to-market PnL into a streaming SHA-256 verifier.
    pub fn hash_into(&self, mark_price: Price, hasher: &mut Sha256) {
        hasher.update_i64(self.net_position.raw());
        hasher.update_i64(self.avg_entry_price.raw());
        hasher.update_i64(self.realized_pnl.raw());
        hasher.update_i64(self.cumulative_fees_1e8);
        hasher.update_i64(self.unrealized_pnl(mark_price).raw());
        hasher.update_i64(self.total_net_pnl(mark_price).raw());
        hasher.update_u64(self.total_fills);
        hasher.update_u64(self.maker_fills);
        hasher.update_u64(self.taker_fills);
        hasher.update_i64(self.total_volume.raw());
        hasher.update_i64(self.max_abs_position.raw());
    }

    /// Formats a `10^-8` fixed-point value into human-readable decimal string (used only in CLI teardown).
    #[must_use]
    pub fn format_1e8(raw: i64) -> String {
        let neg = raw < 0;
        let abs = (raw as i128).abs();
        let whole = abs / SCALE_FACTOR_I128;
        let frac = (abs % SCALE_FACTOR_I128) / 10_000; // 4 decimal places for display
        if neg {
            format!("-{whole}.{frac:04}")
        } else {
            format!("{whole}.{frac:04}")
        }
    }
}
