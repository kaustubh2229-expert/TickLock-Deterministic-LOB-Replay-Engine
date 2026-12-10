use crate::prng::{exp_1e8, sqrt_1e8};
use core::mem::{align_of, size_of};
use core_types::{Price, Qty, Side, TimestampNs, SCALE_FACTOR_I128};

const WINDOW_BUCKETS: usize = 64;
const BPS_DENOM: i128 = 10_000;

/// Functional form for Almgren-Chriss temporary price impact `h(v)`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum TempImpactLaw {
    /// Linear temporary impact: `eta * (q_excess / V_window)`.
    Linear = 0,
    /// Concave square-root temporary impact: `eta * sqrt(q_excess / V_window)`.
    #[default]
    SquareRoot = 1,
}

/// Fixed-point (`10^-8`) configuration for the Almgren-Chriss permanent & temporary impact model.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AlmgrenChrissConfig {
    /// Sliding volume-measurement horizon in nanoseconds (e.g., 1_000_000_000 = 1s).
    pub window_ns: u64,
    /// Participation rate threshold in bps (`0..=10_000`, e.g., `500` = 5% of volume).
    /// Impact remains zero while strategy participation stays at or below this threshold.
    pub participation_threshold_bps: u32,
    /// Permanent price impact coefficient `gamma` at `10^-8` fractional-price scale
    /// (e.g., `500_000` = `0.005` = 50 bps full-window permanent shift).
    pub gamma_1e8: i64,
    /// Temporary price impact coefficient `eta` at `10^-8` fractional-price scale
    /// (e.g., `1_000_000` = `0.010` = 100 bps temporary impact coefficient).
    pub eta_1e8: i64,
    /// Exponential decay time constant `tau` (ns) for temporary impact: `exp(-dt / tau)`.
    pub temp_decay_tau_ns: u64,
    /// Linear vs. concave square-root temporary impact law.
    pub temp_law: TempImpactLaw,
    /// Multiplier (in bps) converting excess participation bps into synthetic book-depth depletion bps.
    /// E.g., `20_000` (2.0x): 5% excess participation withdraws 10% of opposing synthetic depth.
    pub depletion_multiplier_bps: u32,
    /// Hard cap on synthetic book depletion in bps (`0..=9_500`).
    pub max_depletion_bps: u32,
}

impl Default for AlmgrenChrissConfig {
    fn default() -> Self {
        Self {
            window_ns: 1_000_000_000,         // 1 second rolling window
            participation_threshold_bps: 500, // 5.00% participation threshold
            gamma_1e8: 250_000,               // 25 bps permanent coefficient
            eta_1e8: 600_000,                 // 60 bps temporary coefficient
            temp_decay_tau_ns: 200_000_000,   // 200 ms exponential relaxation
            temp_law: TempImpactLaw::SquareRoot,
            depletion_multiplier_bps: 20_000, // 2.0x excess POV liquidity fade
            max_depletion_bps: 8_000,         // cap synthetic depletion at 80%
        }
    }
}

/// Cache-line-aligned (`64B`) impact state snapshot for deterministic auditing and telemetry.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ImpactSnapshot {
    pub ts: TimestampNs,          // offset 0..8
    pub permanent_shift_1e8: i64, // offset 8..16 (signed 10^-8 price shift)
    pub temporary_shift_1e8: i64, // offset 16..24 (signed 10^-8 price shift)
    pub total_shift_1e8: i64,     // offset 24..32 (permanent + temporary)
    pub window_market_vol: Qty,   // offset 32..40
    pub window_strategy_vol: Qty, // offset 40..48
    pub participation_bps: u32,   // offset 48..52
    pub book_depletion_bps: u32,  // offset 52..56
    pub threshold_exceeded: u8,   // offset 56..57
    pub _pad: [u8; 7],            // offset 57..64
}

const _: () = {
    assert!(size_of::<ImpactSnapshot>() == 64);
    assert!(align_of::<ImpactSnapshot>() == 64);
};

#[derive(Copy, Clone, Debug, Default)]
struct VolBucket {
    market_vol_raw: i64,
    strategy_vol_raw: i64,
}

/// Zero-allocation fixed-point Almgren-Chriss temporary & permanent price-impact engine.
#[derive(Copy, Clone, Debug)]
pub struct AlmgrenChrissModel {
    config: AlmgrenChrissConfig,
    bucket_width_ns: u64,
    buckets: [VolBucket; WINDOW_BUCKETS],
    current_bucket_id: u64,
    window_initialized: bool,
    window_market_raw: i64,
    window_strategy_raw: i64,
    permanent_shift_1e8: i64,
    temporary_shift_1e8: i64,
    last_decay_ts: TimestampNs,
    last_participation_bps: u32,
    last_depletion_bps: u32,
}

impl AlmgrenChrissModel {
    #[must_use]
    pub const fn new(config: AlmgrenChrissConfig) -> Self {
        let width = config.window_ns / (WINDOW_BUCKETS as u64);
        let bucket_width_ns = if width == 0 { 1 } else { width };
        Self {
            config,
            bucket_width_ns,
            buckets: [VolBucket {
                market_vol_raw: 0,
                strategy_vol_raw: 0,
            }; WINDOW_BUCKETS],
            current_bucket_id: 0,
            window_initialized: false,
            window_market_raw: 0,
            window_strategy_raw: 0,
            permanent_shift_1e8: 0,
            temporary_shift_1e8: 0,
            last_decay_ts: TimestampNs::ZERO,
            last_participation_bps: 0,
            last_depletion_bps: 0,
        }
    }

    /// Advances the sliding volume window and decays temporary impact to `ts`.
    #[inline]
    pub fn advance_time(&mut self, ts: TimestampNs) {
        self.advance_buckets(ts);
        self.decay_temporary(ts);
        self.recompute_participation_and_depletion();
    }

    /// Records historical market traded volume at `ts` into the sliding participation window.
    #[inline]
    pub fn record_market_volume(&mut self, ts: TimestampNs, qty: Qty) {
        if qty.raw() <= 0 {
            return;
        }
        self.advance_buckets(ts);
        self.decay_temporary(ts);

        let slot = (self.current_bucket_id as usize) & (WINDOW_BUCKETS - 1);
        self.buckets[slot].market_vol_raw =
            self.buckets[slot].market_vol_raw.saturating_add(qty.raw());
        self.window_market_raw = self.window_market_raw.saturating_add(qty.raw());
        self.recompute_participation_and_depletion();
    }

    /// Records a simulated strategy fill at `ts`, updating permanent & temporary Almgren-Chriss
    /// price shifts whenever strategy participation exceeds `participation_threshold_bps`.
    pub fn record_strategy_fill(
        &mut self,
        ts: TimestampNs,
        side: Side,
        qty: Qty,
        ref_mid_price: Price,
    ) -> ImpactSnapshot {
        self.advance_buckets(ts);
        self.decay_temporary(ts);

        if qty.raw() > 0 {
            let slot = (self.current_bucket_id as usize) & (WINDOW_BUCKETS - 1);
            self.buckets[slot].strategy_vol_raw = self.buckets[slot]
                .strategy_vol_raw
                .saturating_add(qty.raw());
            self.window_strategy_raw = self.window_strategy_raw.saturating_add(qty.raw());
        }

        self.recompute_participation_and_depletion();

        let total_vol = self
            .window_market_raw
            .saturating_add(self.window_strategy_raw);
        if qty.raw() > 0 && total_vol > 0 && ref_mid_price.raw() > 0 {
            let thresh_vol = (((total_vol as i128)
                * (self.config.participation_threshold_bps as i128))
                / BPS_DENOM) as i64;
            let excess_qty = self
                .window_strategy_raw
                .saturating_sub(thresh_vol)
                .min(qty.raw());

            if excess_qty > 0 {
                let sign: i128 = match side {
                    Side::Bid => 1,
                    Side::Ask => -1,
                };

                // Normalized excess volume `v_1e8 = excess_qty / total_window_vol` at 10^-8 scale.
                let v_1e8 = (((excess_qty as i128) * SCALE_FACTOR_I128) / (total_vol as i128))
                    .clamp(0, SCALE_FACTOR_I128);

                // Permanent shift: sign * mid * gamma * v
                let perm_frac_1e8 = (v_1e8 * (self.config.gamma_1e8 as i128)) / SCALE_FACTOR_I128;
                let perm_delta =
                    sign * (((ref_mid_price.raw() as i128) * perm_frac_1e8) / SCALE_FACTOR_I128);
                self.permanent_shift_1e8 = self
                    .permanent_shift_1e8
                    .saturating_add(clamp_i128_i64(perm_delta));

                // Temporary shift: sign * mid * eta * h(v)
                let h_v_1e8: i128 = match self.config.temp_law {
                    TempImpactLaw::Linear => v_1e8,
                    TempImpactLaw::SquareRoot => sqrt_1e8(v_1e8 as i64) as i128,
                };
                let temp_frac_1e8 = (h_v_1e8 * (self.config.eta_1e8 as i128)) / SCALE_FACTOR_I128;
                let temp_delta =
                    sign * (((ref_mid_price.raw() as i128) * temp_frac_1e8) / SCALE_FACTOR_I128);
                self.temporary_shift_1e8 = self
                    .temporary_shift_1e8
                    .saturating_add(clamp_i128_i64(temp_delta));
            }
        }

        self.snapshot(ts)
    }

    /// Returns the total current signed impact shift (`permanent + temporary`) at `ts`.
    #[inline]
    #[must_use]
    pub fn total_shift_at(&self, ts: TimestampNs) -> i64 {
        let temp = self.decayed_temp_at(ts);
        self.permanent_shift_1e8.saturating_add(temp)
    }

    /// Shifts a raw historical mid-price by the current Almgren-Chriss permanent + temporary impact.
    #[inline]
    #[must_use]
    pub fn synthetic_mid_price(&self, raw_mid: Price, ts: TimestampNs) -> Price {
        let shift = self.total_shift_at(ts);
        Price::from_raw(raw_mid.raw().saturating_add(shift).max(1))
    }

    /// Applies synthetic liquidity depletion to a resting book level's available quantity
    /// when strategy participation exceeds `participation_threshold_bps` (without mutating `book`).
    #[inline]
    #[must_use]
    pub fn effective_level_qty(&self, raw_level_qty: Qty) -> Qty {
        if raw_level_qty.raw() <= 0 || self.last_depletion_bps == 0 {
            return raw_level_qty;
        }
        let retain_bps = (10_000u32.saturating_sub(self.last_depletion_bps)) as i128;
        let eff = ((raw_level_qty.raw() as i128) * retain_bps) / BPS_DENOM;
        Qty::from_raw(eff as i64)
    }

    /// Returns a 64-byte cache-line-aligned snapshot of impact state at `ts`.
    #[inline]
    #[must_use]
    pub fn snapshot(&self, ts: TimestampNs) -> ImpactSnapshot {
        let temp = self.decayed_temp_at(ts);
        let total = self.permanent_shift_1e8.saturating_add(temp);
        ImpactSnapshot {
            ts,
            permanent_shift_1e8: self.permanent_shift_1e8,
            temporary_shift_1e8: temp,
            total_shift_1e8: total,
            window_market_vol: Qty::from_raw(self.window_market_raw),
            window_strategy_vol: Qty::from_raw(self.window_strategy_raw),
            participation_bps: self.last_participation_bps,
            book_depletion_bps: self.last_depletion_bps,
            threshold_exceeded: (self.last_participation_bps
                > self.config.participation_threshold_bps) as u8,
            _pad: [0u8; 7],
        }
    }

    fn advance_buckets(&mut self, ts: TimestampNs) {
        let bucket_id = ts.as_nanos() / self.bucket_width_ns;
        if !self.window_initialized {
            self.current_bucket_id = bucket_id;
            self.last_decay_ts = ts;
            self.window_initialized = true;
            return;
        }
        if bucket_id <= self.current_bucket_id {
            return;
        }

        let diff = bucket_id - self.current_bucket_id;
        if diff >= WINDOW_BUCKETS as u64 {
            self.buckets = [VolBucket::default(); WINDOW_BUCKETS];
            self.window_market_raw = 0;
            self.window_strategy_raw = 0;
            self.current_bucket_id = bucket_id;
            return;
        }

        for step in 1..=diff {
            let slot = ((self.current_bucket_id + step) as usize) & (WINDOW_BUCKETS - 1);
            self.window_market_raw = self
                .window_market_raw
                .saturating_sub(self.buckets[slot].market_vol_raw);
            self.window_strategy_raw = self
                .window_strategy_raw
                .saturating_sub(self.buckets[slot].strategy_vol_raw);
            self.buckets[slot] = VolBucket::default();
        }
        self.current_bucket_id = bucket_id;
    }

    #[inline]
    fn decayed_temp_at(&self, ts: TimestampNs) -> i64 {
        if self.temporary_shift_1e8 == 0 || ts <= self.last_decay_ts {
            return self.temporary_shift_1e8;
        }
        if self.config.temp_decay_tau_ns == 0 {
            return 0;
        }
        let dt = ts.saturating_sub(self.last_decay_ts);
        let neg_ratio_1e8 = -(((dt as i128) * SCALE_FACTOR_I128)
            / (self.config.temp_decay_tau_ns as i128))
            .min(i64::MAX as i128) as i64;
        let decay_factor_1e8 = exp_1e8(neg_ratio_1e8) as i128;
        (((self.temporary_shift_1e8 as i128) * decay_factor_1e8) / SCALE_FACTOR_I128) as i64
    }

    #[inline]
    fn decay_temporary(&mut self, ts: TimestampNs) {
        if ts > self.last_decay_ts {
            self.temporary_shift_1e8 = self.decayed_temp_at(ts);
            self.last_decay_ts = ts;
        }
    }

    #[inline]
    fn recompute_participation_and_depletion(&mut self) {
        let total = self
            .window_market_raw
            .saturating_add(self.window_strategy_raw);
        if total <= 0 || self.window_strategy_raw <= 0 {
            self.last_participation_bps = 0;
            self.last_depletion_bps = 0;
            return;
        }
        let pov_bps = (((self.window_strategy_raw as i128) * BPS_DENOM) / (total as i128))
            .clamp(0, 10_000) as u32;
        self.last_participation_bps = pov_bps;

        if pov_bps > self.config.participation_threshold_bps {
            let excess_bps = (pov_bps - self.config.participation_threshold_bps) as u64;
            let raw_dep = (excess_bps * (self.config.depletion_multiplier_bps as u64)) / 10_000;
            self.last_depletion_bps = raw_dep.min(self.config.max_depletion_bps as u64) as u32;
        } else {
            self.last_depletion_bps = 0;
        }
    }
}

#[inline(always)]
const fn clamp_i128_i64(v: i128) -> i64 {
    if v > i64::MAX as i128 {
        i64::MAX
    } else if v < i64::MIN as i128 {
        i64::MIN
    } else {
        v as i64
    }
}
