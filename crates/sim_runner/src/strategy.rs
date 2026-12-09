use core::ffi::c_void;
use core::mem::{align_of, size_of};
use core_types::{Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use matching_sim::{OrderSubmitOutcome, StrategyFill, StrategyOrderId, TimeInForce};
use mem_infra::SpscProducer;
use order_book::PriceLevel;
use protocol_codecs::NormalizedEvent;

/// Outbound strategy action discriminant.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum StrategyActionKind {
    #[default]
    NoOp = 0,
    SubmitLimit = 1,
    SubmitMarket = 2,
    Cancel = 3,
    Modify = 4,
}

/// Cache-line-aligned (`64B`) outbound strategy command pushed into `SpscRingBuffer`.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StrategyAction {
    pub strategy_ts: TimestampNs,        // offset 0..8
    pub strat_order_id: StrategyOrderId, // offset 8..16
    pub price: Price,                    // offset 16..24
    pub qty: Qty,                        // offset 24..32
    pub symbol_id: SymbolId,             // offset 32..36
    pub kind: StrategyActionKind,        // offset 36..37
    pub side: Side,                      // offset 37..38
    pub tif: TimeInForce,                // offset 38..39
    pub flags: u8,                       // offset 39..40
    pub _pad: [u8; 24],                  // offset 40..64
}

impl StrategyAction {
    #[inline]
    #[must_use]
    pub const fn submit_limit(
        ts: TimestampNs,
        symbol_id: SymbolId,
        strat_order_id: StrategyOrderId,
        side: Side,
        price: Price,
        qty: Qty,
        tif: TimeInForce,
    ) -> Self {
        Self {
            strategy_ts: ts,
            strat_order_id,
            price,
            qty,
            symbol_id,
            kind: StrategyActionKind::SubmitLimit,
            side,
            tif,
            flags: 0,
            _pad: [0u8; 24],
        }
    }

    #[inline]
    #[must_use]
    pub const fn submit_market(
        ts: TimestampNs,
        symbol_id: SymbolId,
        strat_order_id: StrategyOrderId,
        side: Side,
        qty: Qty,
    ) -> Self {
        Self {
            strategy_ts: ts,
            strat_order_id,
            price: Price::ZERO,
            qty,
            symbol_id,
            kind: StrategyActionKind::SubmitMarket,
            side,
            tif: TimeInForce::Ioc,
            flags: 0,
            _pad: [0u8; 24],
        }
    }

    #[inline]
    #[must_use]
    pub const fn cancel(
        ts: TimestampNs,
        symbol_id: SymbolId,
        strat_order_id: StrategyOrderId,
    ) -> Self {
        Self {
            strategy_ts: ts,
            strat_order_id,
            price: Price::ZERO,
            qty: Qty::ZERO,
            symbol_id,
            kind: StrategyActionKind::Cancel,
            side: Side::Bid,
            tif: TimeInForce::Gtc,
            flags: 0,
            _pad: [0u8; 24],
        }
    }

    #[inline]
    #[must_use]
    pub const fn modify(
        ts: TimestampNs,
        symbol_id: SymbolId,
        strat_order_id: StrategyOrderId,
        new_price: Price,
        new_qty: Qty,
    ) -> Self {
        Self {
            strategy_ts: ts,
            strat_order_id,
            price: new_price,
            qty: new_qty,
            symbol_id,
            kind: StrategyActionKind::Modify,
            side: Side::Bid,
            tif: TimeInForce::Gtc,
            flags: 0,
            _pad: [0u8; 24],
        }
    }
}

/// Two-cache-line (`128B`, `align(64)`) C-ABI L1/L2 book snapshot passed to Rust and C++20/23 strategies.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug)]
pub struct BookSnapshotView {
    // Cache line 0: L1 top-of-book & synthetic impact-adjusted mid
    pub ts: TimestampNs,        // offset 0..8
    pub best_bid: Price,        // offset 8..16
    pub best_bid_qty: Qty,      // offset 16..24
    pub best_ask: Price,        // offset 24..32
    pub best_ask_qty: Qty,      // offset 32..40
    pub synthetic_mid: Price,   // offset 40..48
    pub net_position: Qty,      // offset 48..56
    pub total_net_pnl_1e8: i64, // offset 56..64

    // Cache line 1: Zero-copy L2 contiguous PriceLevel pointers + depth metadata
    pub bid_levels_ptr: *const PriceLevel, // offset 64..72
    pub ask_levels_ptr: *const PriceLevel, // offset 72..80
    pub bid_depth: u32,                    // offset 80..84
    pub ask_depth: u32,                    // offset 84..88
    pub symbol_id: SymbolId,               // offset 88..92
    pub has_bid: u8,                       // offset 92..93
    pub has_ask: u8,                       // offset 93..94
    pub _pad: [u8; 34],                    // offset 94..128
}

impl BookSnapshotView {
    /// Safe zero-copy view of L2 bid levels (strictly descending).
    #[inline]
    #[must_use]
    pub fn bid_levels(&self) -> &[PriceLevel] {
        if self.bid_depth == 0 || self.bid_levels_ptr.is_null() {
            &[]
        } else {
            // SAFETY: Constructed exclusively from live `LimitOrderBook::bid_levels()` for callback duration.
            unsafe { core::slice::from_raw_parts(self.bid_levels_ptr, self.bid_depth as usize) }
        }
    }

    /// Safe zero-copy view of L2 ask levels (strictly ascending).
    #[inline]
    #[must_use]
    pub fn ask_levels(&self) -> &[PriceLevel] {
        if self.ask_depth == 0 || self.ask_levels_ptr.is_null() {
            &[]
        } else {
            // SAFETY: Constructed exclusively from live `LimitOrderBook::ask_levels()` for callback duration.
            unsafe { core::slice::from_raw_parts(self.ask_levels_ptr, self.ask_depth as usize) }
        }
    }
}

const _: () = {
    assert!(size_of::<StrategyAction>() == 64);
    assert!(align_of::<StrategyAction>() == 64);
    assert!(size_of::<BookSnapshotView>() == 128);
    assert!(align_of::<BookSnapshotView>() == 64);
};

/// Zero-allocation static strategy interface (monomorphized; zero `dyn` vtable dispatch).
pub trait ExecutionStrategy {
    /// Invoked on every L1/L2/L3 book update; emits zero or more `StrategyAction`s into `out`.
    fn on_book_update<const N: usize>(
        &mut self,
        view: &BookSnapshotView,
        l3_event: &NormalizedEvent,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    );

    /// Invoked immediately on every synthetic maker or taker fill.
    fn on_fill<const N: usize>(
        &mut self,
        fill: &StrategyFill,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    );

    /// Invoked when an in-flight cancel arrives after the target order already filled or vanished.
    fn on_cancel_reject<const N: usize>(
        &mut self,
        strat_order_id: StrategyOrderId,
        ts: TimestampNs,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    );

    /// Invoked when the gateway has processed a strategy order submission.
    #[inline]
    fn on_order_result<const N: usize>(
        &mut self,
        _outcome: &OrderSubmitOutcome,
        _ts: TimestampNs,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
    }

    /// Invoked when a previously requested cancel is accepted by the gateway.
    #[inline]
    fn on_cancel_accepted<const N: usize>(
        &mut self,
        _strat_order_id: StrategyOrderId,
        _ts: TimestampNs,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
    }
}

// ====================================================================== =======
// C-ABI `extern "C"` Strategy Callback Bridge (for C++20/23 Quant Strategies)
// ====================================================================== =======

/// C-ABI function pointer allowing external C++20/23 strategies to push a `StrategyAction`
/// directly into the outbound `SpscRingBuffer` (`1` = enqueued, `0` = ring full).
pub type CEmitActionFn =
    unsafe extern "C" fn(emitter_ctx: *mut c_void, action: *const StrategyAction) -> i32;

/// C-ABI emitter passed to external `extern "C"` strategy callbacks.
#[repr(C)]
#[derive(Copy, Clone, Debug)]
pub struct CActionEmitter {
    pub ctx: *mut c_void,
    pub emit_fn: CEmitActionFn,
}

impl CActionEmitter {
    /// Helper for Rust or C FFI callers to emit an action through `CActionEmitter`.
    #[inline(always)]
    pub fn emit(&self, action: &StrategyAction) -> bool {
        // SAFETY: `self.ctx` and `self.emit_fn` are paired by `CStrategyAdapter` for the callback scope.
        unsafe { (self.emit_fn)(self.ctx, action as *const StrategyAction) != 0 }
    }
}

/// C-ABI callback vtable enabling external C++20/23 quant strategies to link directly into `sim_runner`.
#[repr(C)]
#[derive(Copy, Clone)]
pub struct CStrategyCallbacks {
    pub user_data: *mut c_void,
    pub on_book_update: Option<
        unsafe extern "C" fn(
            user_data: *mut c_void,
            view: *const BookSnapshotView,
            l3_event: *const NormalizedEvent,
            emitter: *const CActionEmitter,
        ),
    >,
    pub on_fill: Option<
        unsafe extern "C" fn(
            user_data: *mut c_void,
            fill: *const StrategyFill,
            emitter: *const CActionEmitter,
        ),
    >,
    pub on_cancel_reject: Option<
        unsafe extern "C" fn(
            user_data: *mut c_void,
            strat_order_id: u64,
            ts_ns: u64,
            emitter: *const CActionEmitter,
        ),
    >,
}

/// Adapter implementing `ExecutionStrategy` over a C-ABI `CStrategyCallbacks` struct with zero heap overhead.
pub struct CStrategyAdapter {
    callbacks: CStrategyCallbacks,
}

impl CStrategyAdapter {
    /// Wraps an externally supplied C-ABI callback struct.
    ///
    /// # Safety
    /// Caller guarantees `callbacks.user_data` remains valid for the lifetime of `CStrategyAdapter`
    /// and all non-null function pointers uphold C-ABI safety without storing borrowed pointers past return.
    #[must_use]
    pub const unsafe fn new(callbacks: CStrategyCallbacks) -> Self {
        Self { callbacks }
    }
}

unsafe extern "C" fn spsc_emit_trampoline<const N: usize>(
    ctx: *mut c_void,
    action: *const StrategyAction,
) -> i32 {
    if ctx.is_null() || action.is_null() {
        return 0;
    }
    // SAFETY: `ctx` was created from `&mut SpscProducer<'_, StrategyAction, N>` on the stack
    // for the synchronous duration of the callback, and `action` is a valid aligned pointer.
    unsafe {
        let producer = &mut *ctx.cast::<SpscProducer<'_, StrategyAction, N>>();
        let act = *action;
        if producer.try_push(act).is_ok() {
            1
        } else {
            0
        }
    }
}

impl ExecutionStrategy for CStrategyAdapter {
    #[inline]
    fn on_book_update<const N: usize>(
        &mut self,
        view: &BookSnapshotView,
        l3_event: &NormalizedEvent,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if let Some(cb) = self.callbacks.on_book_update {
            let emitter = CActionEmitter {
                ctx: (out as *mut SpscProducer<'_, StrategyAction, N>).cast::<c_void>(),
                emit_fn: spsc_emit_trampoline::<N>,
            };
            // SAFETY: All pointers remain valid for the synchronous duration of `cb`.
            unsafe {
                cb(
                    self.callbacks.user_data,
                    view as *const BookSnapshotView,
                    l3_event as *const NormalizedEvent,
                    &emitter as *const CActionEmitter,
                );
            }
        }
    }

    #[inline]
    fn on_fill<const N: usize>(
        &mut self,
        fill: &StrategyFill,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if let Some(cb) = self.callbacks.on_fill {
            let emitter = CActionEmitter {
                ctx: (out as *mut SpscProducer<'_, StrategyAction, N>).cast::<c_void>(),
                emit_fn: spsc_emit_trampoline::<N>,
            };
            // SAFETY: All pointers remain valid for the synchronous duration of `cb`.
            unsafe {
                cb(
                    self.callbacks.user_data,
                    fill as *const StrategyFill,
                    &emitter as *const CActionEmitter,
                );
            }
        }
    }

    #[inline]
    fn on_cancel_reject<const N: usize>(
        &mut self,
        strat_order_id: StrategyOrderId,
        ts: TimestampNs,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if let Some(cb) = self.callbacks.on_cancel_reject {
            let emitter = CActionEmitter {
                ctx: (out as *mut SpscProducer<'_, StrategyAction, N>).cast::<c_void>(),
                emit_fn: spsc_emit_trampoline::<N>,
            };
            // SAFETY: All pointers remain valid for the synchronous duration of `cb`.
            unsafe {
                cb(
                    self.callbacks.user_data,
                    strat_order_id.0,
                    ts.as_nanos(),
                    &emitter as *const CActionEmitter,
                );
            }
        }
    }
}

// ====================================================================== =======
// Sample Benchmark Strategy: Inventory-Skewed Market Maker + L1 Queue Jumper
// ====================================================================== =======

/// Fixed-point configuration for `MarketMakerQueueJumper`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MarketMakerConfig {
    pub symbol_id: SymbolId,
    /// Minimum tick increment at `10^-8` scale (e.g., `1_000_000` = `$0.01`).
    pub tick_size_1e8: i64,
    /// Passive quote order quantity (`10^-8` scale).
    pub quote_qty: Qty,
    /// Maximum absolute inventory (`10^-8` scale) before one-sided quoting halts.
    pub max_abs_inventory: Qty,
    /// Inventory unit size that triggers 1 tick of quote skew (`10^-8` scale).
    pub skew_step_qty: Qty,
    /// Imbalance ratio numerator (e.g., `2` -> penny-jump when opposing top qty is >= 2x).
    pub jump_imbalance_ratio: i64,
    /// Minimum cooldown (ns) between requotes to bound message rate.
    pub min_requote_interval_ns: u64,
}

impl Default for MarketMakerConfig {
    fn default() -> Self {
        Self {
            symbol_id: SymbolId(1),
            tick_size_1e8: 1_000_000, // $0.01
            quote_qty: Qty::from_raw(25 * SCALE_FACTOR),
            max_abs_inventory: Qty::from_raw(250 * SCALE_FACTOR),
            skew_step_qty: Qty::from_raw(50 * SCALE_FACTOR),
            jump_imbalance_ratio: 2,
            min_requote_interval_ns: 20_000, // 20 us
        }
    }
}

/// Zero-allocation benchmark strategy combining two-sided inventory-skewed market making
/// with spread-gated L1 imbalance queue jumping.
#[derive(Copy, Clone, Debug)]
pub struct MarketMakerQueueJumper {
    cfg: MarketMakerConfig,
    next_order_id: u64,
    active_bid: Option<(StrategyOrderId, Price)>,
    active_ask: Option<(StrategyOrderId, Price)>,
    net_position_raw: i64,
    last_quote_ts: TimestampNs,
    pub quotes_sent: u64,
    pub queue_jumps: u64,
    pub cancels_sent: u64,
    pub cancel_rejects_seen: u64,
}

impl MarketMakerQueueJumper {
    #[must_use]
    pub const fn new(cfg: MarketMakerConfig) -> Self {
        Self {
            cfg,
            next_order_id: 1,
            active_bid: None,
            active_ask: None,
            net_position_raw: 0,
            last_quote_ts: TimestampNs::ZERO,
            quotes_sent: 0,
            queue_jumps: 0,
            cancels_sent: 0,
            cancel_rejects_seen: 0,
        }
    }

    #[inline(always)]
    fn alloc_id(&mut self) -> StrategyOrderId {
        let id = StrategyOrderId(self.next_order_id);
        self.next_order_id = self.next_order_id.wrapping_add(1);
        id
    }
}

impl ExecutionStrategy for MarketMakerQueueJumper {
    #[inline]
    fn on_book_update<const N: usize>(
        &mut self,
        view: &BookSnapshotView,
        _l3_event: &NormalizedEvent,
        out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        if view.has_bid == 0 || view.has_ask == 0 {
            return;
        }
        if view.ts.saturating_sub(self.last_quote_ts) < self.cfg.min_requote_interval_ns {
            return;
        }

        let bid_raw = view.best_bid.raw();
        let ask_raw = view.best_ask.raw();
        let spread = ask_raw - bid_raw;
        let tick = self.cfg.tick_size_1e8;
        if spread < tick {
            return;
        }

        // Inventory skew: long inventory lowers both quotes to attract sellers/shed risk.
        let skew_ticks = if self.cfg.skew_step_qty.raw() > 0 {
            (self.net_position_raw / self.cfg.skew_step_qty.raw()).clamp(-3, 3)
        } else {
            0
        };
        let skew_offset = skew_ticks * tick;

        let mut target_bid = bid_raw.saturating_sub(skew_offset).min(ask_raw - tick);
        let mut target_ask = ask_raw.saturating_sub(skew_offset).max(bid_raw + tick);

        // Queue-jumping rule: when spread >= 2 ticks and L1 queue imbalance favors a side,
        // penny-jump 1 tick inside the spread to secure front-of-queue FIFO priority.
        if spread >= 2 * tick {
            let bq = view.best_bid_qty.raw();
            let aq = view.best_ask_qty.raw();
            let ratio = self.cfg.jump_imbalance_ratio;

            if bq > 0 && aq > 0 && bq >= aq.saturating_mul(ratio) && skew_ticks <= 0 {
                let jumped = bid_raw + tick;
                if jumped < ask_raw {
                    target_bid = jumped;
                    self.queue_jumps += 1;
                }
            } else if bq > 0 && aq > 0 && aq >= bq.saturating_mul(ratio) && skew_ticks >= 0 {
                let jumped = ask_raw - tick;
                if jumped > bid_raw {
                    target_ask = jumped;
                    self.queue_jumps += 1;
                }
            }
        }

        if target_bid >= target_ask {
            return;
        }

        let max_inv = self.cfg.max_abs_inventory.raw();
        let want_bid = self.net_position_raw < max_inv;
        let want_ask = self.net_position_raw > -max_inv;
        let target_bid_px = Price::from_raw(target_bid);
        let target_ask_px = Price::from_raw(target_ask);

        // Manage Bid leg
        let bid_needs_update = match (want_bid, self.active_bid) {
            (false, Some(_)) => true,
            (true, Some((_, px))) => px != target_bid_px,
            (true, None) => true,
            (false, None) => false,
        };
        if bid_needs_update {
            if let Some((old_id, _)) = self.active_bid.take() {
                if out
                    .try_push(StrategyAction::cancel(view.ts, self.cfg.symbol_id, old_id))
                    .is_ok()
                {
                    self.cancels_sent += 1;
                }
            }
            if want_bid {
                let new_id = self.alloc_id();
                let act = StrategyAction::submit_limit(
                    view.ts,
                    self.cfg.symbol_id,
                    new_id,
                    Side::Bid,
                    target_bid_px,
                    self.cfg.quote_qty,
                    TimeInForce::PostOnly,
                );
                if out.try_push(act).is_ok() {
                    self.active_bid = Some((new_id, target_bid_px));
                    self.quotes_sent += 1;
                }
            }
        }

        // Manage Ask leg
        let ask_needs_update = match (want_ask, self.active_ask) {
            (false, Some(_)) => true,
            (true, Some((_, px))) => px != target_ask_px,
            (true, None) => true,
            (false, None) => false,
        };
        if ask_needs_update {
            if let Some((old_id, _)) = self.active_ask.take() {
                if out
                    .try_push(StrategyAction::cancel(view.ts, self.cfg.symbol_id, old_id))
                    .is_ok()
                {
                    self.cancels_sent += 1;
                }
            }
            if want_ask {
                let new_id = self.alloc_id();
                let act = StrategyAction::submit_limit(
                    view.ts,
                    self.cfg.symbol_id,
                    new_id,
                    Side::Ask,
                    target_ask_px,
                    self.cfg.quote_qty,
                    TimeInForce::PostOnly,
                );
                if out.try_push(act).is_ok() {
                    self.active_ask = Some((new_id, target_ask_px));
                    self.quotes_sent += 1;
                }
            }
        }

        self.last_quote_ts = view.ts;
    }

    #[inline]
    fn on_fill<const N: usize>(
        &mut self,
        fill: &StrategyFill,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        let signed = match fill.side {
            Side::Bid => fill.exec_qty.raw(),
            Side::Ask => -fill.exec_qty.raw(),
        };
        self.net_position_raw = self.net_position_raw.saturating_add(signed);

        if fill.is_complete != 0 {
            if let Some((id, _)) = self.active_bid {
                if id == fill.strat_order_id {
                    self.active_bid = None;
                }
            }
            if let Some((id, _)) = self.active_ask {
                if id == fill.strat_order_id {
                    self.active_ask = None;
                }
            }
        }
    }

    #[inline]
    fn on_cancel_reject<const N: usize>(
        &mut self,
        strat_order_id: StrategyOrderId,
        _ts: TimestampNs,
        _out: &mut SpscProducer<'_, StrategyAction, N>,
    ) {
        self.cancel_rejects_seen += 1;
        if let Some((id, _)) = self.active_bid {
            if id == strat_order_id {
                self.active_bid = None;
            }
        }
        if let Some((id, _)) = self.active_ask {
            if id == strat_order_id {
                self.active_ask = None;
            }
        }
    }
}
