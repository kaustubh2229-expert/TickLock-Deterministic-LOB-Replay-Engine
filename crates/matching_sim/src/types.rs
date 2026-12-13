use core::mem::{align_of, size_of};
use core_types::{Notional, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR_I128};
use mem_infra::{MemError, SlabIndex, SlabSlot};
use order_book::BookError;

/// Basis-points denominator (`10_000` bps == 100.00%).
pub const BPS_DENOM: i128 = 10_000;

/// Isolated namespace for synthetic strategy orders—never collides with historical `OrderId`.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct StrategyOrderId(pub u64);

/// Liquidity classification driving maker vs. taker fee calculation.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum LiquidityRole {
    #[default]
    Maker = 0,
    Taker = 1,
}

/// Lifecycle state of a synthetic strategy order.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum SynthOrderStatus {
    #[default]
    Resting = 0,
    PartiallyFilled = 1,
    Filled = 2,
    Canceled = 3,
    Rejected = 4,
}
/// Order time-in-force policy for synthetic strategy submissions.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum TimeInForce {
    #[default]
    Gtc = 0,
    Ioc = 1,
    PostOnly = 2,
    /// Fill the complete quantity immediately or cancel without resting.
    Fok = 3,
}

/// Queue-advancement and fill-probability bound mode.
/// For any identical replay stream, filled volume satisfies:
/// `Conservative <= ExactFifo <= Optimistic`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum FillMode {
    /// Best-case upper bound: cancels remove `qty_ahead` first, zero hidden reserve ahead,
    /// dark/non-cross `'P'` trades deplete queue ahead directly.
    Optimistic = 0,
    /// Exact L3 FIFO priority: uses historical `(entry_ts, arrival_seq)` for exact ahead/behind
    /// cancel attribution (falling back to exact `i128` proportional decay if unanchored),
    /// respects hidden iceberg reserve on `'P'` trades, and applies `fill_prob_bps`.
    #[default]
    ExactFifo = 1,
    /// Worst-case lower bound: cancels remove `qty_behind` first, detected icebergs replenish
    /// `hidden_qty_ahead`, `'P'` trades never fill lit resting orders, and applies conservative
    /// fill-probability scaling.
    Conservative = 2,
}

/// Fixed-point (`10^-8`) maker/taker fee schedule supporting both notional-rate and per-unit fees.
/// Positive values represent fees paid; negative values represent rebates earned.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct FeeSchedule {
    /// Proportional maker rate at `10^-8` scale (`1 bps` = `10_000`; `-2 bps` rebate = `-20_000`).
    pub maker_rate_1e8: i64,
    /// Proportional taker rate at `10^-8` scale (`3 bps` fee = `30_000`).
    pub taker_rate_1e8: i64,
    /// Per-unit maker fee at `10^-8` scale (e.g., `-$0.0020/share` = `-200_000`).
    pub maker_per_unit_1e8: i64,
    /// Per-unit taker fee at `10^-8` scale (e.g., `+$0.0030/share` = `+300_000`).
    pub taker_per_unit_1e8: i64,
}
impl FeeSchedule {
    /// Constructs a proportional schedule from integer tenths of a basis point
    /// (e.g., `-20` = `-2.0 bps` maker rebate, `30` = `+3.0 bps` taker fee).
    #[must_use]
    pub const fn from_tenths_bps(maker_tenths_bps: i64, taker_tenths_bps: i64) -> Self {
        Self {
            maker_rate_1e8: maker_tenths_bps * 1_000,
            taker_rate_1e8: taker_tenths_bps * 1_000,
            maker_per_unit_1e8: 0,
            taker_per_unit_1e8: 0,
        }
    }

    /// Constructs a per-share / per-unit fixed schedule at `10^-8` scale.
    #[must_use]
    pub const fn from_per_unit_1e8(maker_per_unit_1e8: i64, taker_per_unit_1e8: i64) -> Self {
        Self {
            maker_rate_1e8: 0,
            taker_rate_1e8: 0,
            maker_per_unit_1e8,
            taker_per_unit_1e8,
        }
    }

    /// Computes exact signed fee in `10^-8` fixed-point units using `i128` intermediates.
    #[inline]
    #[must_use]
    pub const fn compute_fee_1e8(&self, price: Price, qty: Qty, role: LiquidityRole) -> i64 {
        let (rate_1e8, per_unit_1e8) = match role {
            LiquidityRole::Maker => (self.maker_rate_1e8, self.maker_per_unit_1e8),
            LiquidityRole::Taker => (self.taker_rate_1e8, self.taker_per_unit_1e8),
        };

        let notional_1e8 = price.notional_i128(qty);
        let rate_fee = (notional_1e8 * (rate_1e8 as i128)) / SCALE_FACTOR_I128;
        let unit_fee = ((qty.raw() as i128) * (per_unit_1e8 as i128)) / SCALE_FACTOR_I128;
        let total = rate_fee + unit_fee;

        if total > i64::MAX as i128 {
            i64::MAX
        } else if total < i64::MIN as i128 {
            i64::MIN
        } else {
            total as i64
        }
    }
}

/// Deterministic fixed-point parameters for hidden/iceberg order modeling (zero floats).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct IcebergConfig {
    /// Initial hidden reserve ahead as a fraction (`0..=10_000` bps) of visible `qty_ahead`
    /// when a synthetic order joins a non-empty price level.
    pub initial_hidden_ratio_bps: u32,
    /// Time window (ns) after a full historical order execution within which a new historical
    /// `Add` at the same `(side, price)` is classified as an iceberg peak replenishment.
    pub replenish_window_ns: u64,
    /// Hidden reserve added upon detected iceberg replenishment as bps (`0..=50_000`) of the
    /// replenished peak size.
    pub replenish_reserve_bps: u32,
    /// Upper bound on iceberg replenishments charged against a single synthetic order.
    pub max_replenishments_per_order: u32,
}

impl Default for IcebergConfig {
    fn default() -> Self {
        Self {
            initial_hidden_ratio_bps: 0,
            replenish_window_ns: 50_000, // 50 microseconds
            replenish_reserve_bps: 10_000,
            max_replenishments_per_order: 8,
        }
    }
}

/// Configurable integer fill-probability bounds (`0..=10_000` bps; `10_000` == 100%).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FillProbabilityBounds {
    /// Fill capture probability on lit executions in `Optimistic` mode (default `10_000`).
    pub optimistic_bps: u32,
    /// Fill capture probability on lit executions in `ExactFifo` mode (default `10_000`).
    pub exact_fifo_bps: u32,
    /// Fill capture probability on dark/non-cross `'P'` trades in `ExactFifo` mode (default `10_000`).
    pub exact_fifo_p_trade_bps: u32,
    /// Fill capture probability on lit executions in `Conservative` mode (default `10_000`,
    /// or e.g. `5_000` for 50% adverse-selection haircut).
    pub conservative_bps: u32,
}

impl Default for FillProbabilityBounds {
    fn default() -> Self {
        Self {
            optimistic_bps: 10_000,
            exact_fifo_bps: 10_000,
            exact_fifo_p_trade_bps: 10_000,
            conservative_bps: 10_000,
        }
    }
}

/// Full configuration for `MatchingSimulator`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SimConfig {
    pub symbol_id: SymbolId,
    pub max_strategy_orders: u32,
    pub max_historical_orders: usize,
    pub fill_mode: FillMode,
    pub fees: FeeSchedule,
    pub iceberg: IcebergConfig,
    pub prob_bounds: FillProbabilityBounds,
}

impl SimConfig {
    #[must_use]
    pub fn default_for_symbol(symbol_id: SymbolId) -> Self {
        Self {
            symbol_id,
            max_strategy_orders: 4_096,
            max_historical_orders: 131_072,
            fill_mode: FillMode::ExactFifo,
            fees: FeeSchedule::from_tenths_bps(-20, 30), // -2.0 bps maker rebate, +3.0 bps taker fee
            iceberg: IcebergConfig::default(),
            prob_bounds: FillProbabilityBounds::default(),
        }
    }

    /// Computes a conservative `ArenaMemory` byte budget sufficient for `MatchingSimulator::new_in`.
    #[must_use]
    pub const fn required_arena_bytes(&self) -> usize {
        let strat_cap = self.max_strategy_orders as usize;
        let synth_slab_bytes =
            strat_cap * size_of::<SlabSlot<SyntheticOrder>>() + (strat_cap / 8) + 256;
        let synth_map_bytes =
            crate::flat_map::FlatU64Map::<SlabIndex>::required_bytes(strat_cap) + 256;
        let hist_map_bytes =
            crate::flat_map::FlatU64Map::<u64>::required_bytes(self.max_historical_orders) + 256;
        synth_slab_bytes + synth_map_bytes + hist_map_bytes + 4096
    }
}

/// Two-cache-line (`128B`, `align(64)`) synthetic strategy order state stored in `SlabAllocator`.
/// Cache line 0 holds hot queue & fill quantities; cache line 1 holds anchors & intrusive links.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SyntheticOrder {
    // --- Cache line 0 (bytes 0..64): hot queue-position & quantity state ---
    pub strat_order_id: StrategyOrderId, // offset 0..8
    pub price: Price,                    // offset 8..16
    pub orig_qty: Qty,                   // offset 16..24
    pub leaves_qty: Qty,                 // offset 24..32
    pub filled_qty: Qty,                 // offset 32..40
    pub qty_ahead: Qty,                  // offset 40..48
    pub qty_behind: Qty,                 // offset 48..56
    pub hidden_qty_ahead: Qty,           // offset 56..64

    // --- Cache line 1 (bytes 64..128): deterministic anchors, fees & intrusive links ---
    pub insert_ts: TimestampNs,       // offset 64..72
    pub insert_hist_seq: u64,         // offset 72..80
    pub insert_synth_seq: u64,        // offset 80..88
    pub cumulative_fees_1e8: i64,     // offset 88..96
    pub iceberg_replenish_count: u32, // offset 96..100
    pub prev_active: SlabIndex,       // offset 100..104
    pub next_active: SlabIndex,       // offset 104..108
    pub symbol_id: SymbolId,          // offset 108..112
    pub side: Side,                   // offset 112..113
    pub status: SynthOrderStatus,     // offset 113..114
    pub has_exact_anchor: u8,         // offset 114..115
    pub post_only: u8,                // offset 115..116
    pub _pad: [u8; 12],               // offset 116..128
}

/// Cache-line-aligned (`64B`) execution fill generated for a synthetic strategy order.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StrategyFill {
    pub strat_order_id: StrategyOrderId, // offset 0..8
    pub ts: TimestampNs,                 // offset 8..16
    pub exec_price: Price,               // offset 16..24
    pub exec_qty: Qty,                   // offset 24..32
    pub leaves_qty: Qty,                 // offset 32..40
    pub notional: Notional,              // offset 40..48
    pub fee_1e8: i64,                    // offset 48..56
    pub symbol_id: SymbolId,             // offset 56..60
    pub side: Side,                      // offset 60..61
    pub liquidity: LiquidityRole,        // offset 61..62
    pub is_complete: u8,                 // offset 62..63
    pub _pad: [u8; 1],                   // offset 63..64
}

/// Result of submitting or modifying a synthetic strategy order.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct OrderSubmitOutcome {
    pub strat_order_id: StrategyOrderId,
    pub status: SynthOrderStatus,
    pub filled_qty: Qty,
    pub leaves_qty: Qty,
    pub fill_count: usize,
    pub initial_qty_ahead: Qty,
    pub initial_hidden_ahead: Qty,
}

/// Aggregate deterministic simulation telemetry (fixed-point `10^-8` accounting).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct SimMetrics {
    pub maker_fills: u64,
    pub taker_fills: u64,
    pub maker_volume: Qty,
    pub taker_volume: Qty,
    /// Cumulative signed fees in `10^-8` units (negative means net maker rebates earned).
    pub net_fees_1e8: i64,
    pub iceberg_replenishments_detected: u64,
}

/// Deterministic matching simulator errors.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum SimError {
    Mem(MemError),
    Book(BookError),
    InvalidQty,
    DuplicateStrategyOrderId(StrategyOrderId),
    StrategyOrderNotFound(StrategyOrderId),
    StrategyCapacityExceeded,
    HistoricalSeqCapacityExceeded,
}

impl From<MemError> for SimError {
    #[inline]
    fn from(e: MemError) -> Self {
        Self::Mem(e)
    }
}

impl From<BookError> for SimError {
    #[inline]
    fn from(e: BookError) -> Self {
        Self::Book(e)
    }
}

const _: () = {
    assert!(size_of::<SyntheticOrder>() == 128);
    assert!(align_of::<SyntheticOrder>() == 64);
    assert!(size_of::<SlabSlot<SyntheticOrder>>() == 128);
    assert!(size_of::<StrategyFill>() == 64);
    assert!(align_of::<StrategyFill>() == 64);
};
