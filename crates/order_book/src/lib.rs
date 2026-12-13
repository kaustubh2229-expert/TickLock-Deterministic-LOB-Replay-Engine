#![deny(unsafe_op_in_unsafe_fn, clippy::float_arithmetic, clippy::float_cmp)]
#![allow(clippy::doc_overindented_list_items)]

pub mod order_map;

pub use cpp_kernels::{
    has_avx512_support, scan_levels_and_vwap, scan_levels_and_vwap_scalar, PriceLevel,
    VwapScanResult, NO_INDEX,
};
pub use order_map::OrderMap;

use core::cmp::Ordering;
use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::ptr::{self, NonNull};
use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs};
use mem_infra::{ArenaMemory, MemError, SlabAllocator, SlabIndex, SlabSlot, CACHE_LINE_SIZE};

/// Cache-line-aligned (`64B`) L3 intrusive order node stored inside `SlabAllocator<OrderNode>`.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OrderNode {
    pub order_id: OrderId,     // offset 0..8
    pub price: Price,          // offset 8..16
    pub qty: Qty,              // offset 16..24
    pub entry_ts: TimestampNs, // offset 24..32
    pub prev_order: SlabIndex, // offset 32..36
    pub next_order: SlabIndex, // offset 36..40
    pub level_idx: SlabIndex,  // offset 40..44
    pub side: Side,            // offset 44..45
    pub _pad: [u8; 19],        // offset 45..64
}

const _: () = {
    assert!(size_of::<OrderNode>() == 64);
    assert!(align_of::<OrderNode>() == 64);
    assert!(size_of::<SlabSlot<OrderNode>>() == 64);
    assert!(size_of::<SlabSlot<PriceLevel>>() == 64);
};

/// Deterministic fill record emitted when an incoming order crosses resting liquidity.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct FillRecord {
    pub resting_order_id: OrderId,
    pub aggressive_order_id: OrderId,
    pub exec_price: Price,
    pub exec_qty: Qty,
    pub ts: TimestampNs,
    pub aggressive_side: u8,
    pub resting_fully_filled: u8,
    pub _pad: [u8; 22],
}

const _: () = {
    assert!(size_of::<FillRecord>() == 64);
    assert!(align_of::<FillRecord>() == 64);
};

/// Result of `add_limit_order` or `modify_order`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct AddOutcome {
    pub filled_qty: Qty,
    pub leaves_qty: Qty,
    pub fill_count: usize,
    pub resting_slab_idx: Option<SlabIndex>,
}

/// Result of `cancel_order` or `execute_order`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ReduceOutcome {
    pub reduced_qty: Qty,
    pub remaining_qty: Qty,
    pub price: Price,
    pub side: u8,
    pub removed_order: bool,
}

/// Deterministic L3 order book error surface.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BookError {
    Mem(MemError),
    InvalidQty,
    DuplicateOrderId(OrderId),
    OrderNotFound(OrderId),
    OrderCapacityExceeded,
    LevelCapacityExceeded,
}

impl From<MemError> for BookError {
    #[inline]
    fn from(e: MemError) -> Self {
        Self::Mem(e)
    }
}

/// Capacity configuration for a single-symbol `LimitOrderBook`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OrderBookConfig {
    pub symbol_id: SymbolId,
    pub max_orders: u32,
    pub max_levels_per_side: u32,
}

impl OrderBookConfig {
    /// Default institutional sizing: 131,072 active orders and 8,192 active levels per side.
    #[must_use]
    pub const fn default_for_symbol(symbol_id: SymbolId) -> Self {
        Self {
            symbol_id,
            max_orders: 131_072,
            max_levels_per_side: 8_192,
        }
    }

    /// Computes a conservative `ArenaMemory` byte budget sufficient for `LimitOrderBook::new_in`.
    #[must_use]
    pub const fn required_arena_bytes(&self) -> usize {
        let orders = self.max_orders as usize;
        let total_levels = (self.max_levels_per_side as usize) * 2;
        let order_slab_bytes = orders * size_of::<SlabSlot<OrderNode>>() + (orders / 8) + 256;
        let level_slab_bytes =
            total_levels * size_of::<SlabSlot<PriceLevel>>() + (total_levels / 8) + 256;
        let flat_sides_bytes = total_levels * size_of::<PriceLevel>() + 256;
        let map_bytes = OrderMap::required_bytes(orders) + 256;
        order_slab_bytes + level_slab_bytes + flat_sides_bytes + map_bytes + 4096
    }
}

/// Contiguous sorted array of `PriceLevel` structs backed by `ArenaMemory`.
/// - `is_bid == true`: sorted strictly descending (`levels[0]` is `best_bid`).
/// - `is_bid == false`: sorted strictly ascending (`levels[0]` is `best_ask`).
struct FlatLevelSide<'arena> {
    ptr: NonNull<PriceLevel>,
    len: usize,
    cap: usize,
    is_bid: bool,
    _marker: PhantomData<&'arena mut [PriceLevel]>,
}

// SAFETY: Exclusively owns its arena slice for `'arena`. unsafe impl Send for FlatLevelSide<'_> {}

impl<'arena> FlatLevelSide<'arena> {
    fn new_in(arena: &'arena ArenaMemory, cap: usize, is_bid: bool) -> Result<Self, MemError> {
        if cap == 0 {
            return Err(MemError::ZeroCapacity);
        }
        let ptr = arena.alloc_zeroed_array::<PriceLevel, CACHE_LINE_SIZE>(cap)?;
        Ok(Self {
            ptr,
            len: 0,
            cap,
            is_bid,
            _marker: PhantomData,
        })
    }

    #[inline]
    fn as_slice(&self) -> &[PriceLevel] {
        // SAFETY: `self.ptr` is valid for `self.len <= self.cap` initialized elements.
        unsafe { core::slice::from_raw_parts(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    fn as_mut_slice(&mut self) -> &mut [PriceLevel] {
        // SAFETY: Exclusive `&mut self`; `self.ptr` is valid for `self.len <= self.cap`.
        unsafe { core::slice::from_raw_parts_mut(self.ptr.as_ptr(), self.len) }
    }

    #[inline]
    fn best(&self) -> Option<&PriceLevel> {
        if self.len == 0 {
            None
        } else {
            Some(&self.as_slice()[0])
        }
    }

    /// Binary search returning `Ok(pos)` if `price` exists, or `Err(insert_pos)` preserving sort order.
    #[inline]
    fn find_pos(&self, price: Price) -> Result<usize, usize> {
        let slice = self.as_slice();
        let is_bid = self.is_bid;
        slice.binary_search_by(|lvl| {
            if is_bid {
                price.cmp(&lvl.price) // descending
            } else {
                lvl.price.cmp(&price) // ascending
            }
        })
    }

    /// Inserts `level` at `pos`, shifting `[pos..len]` right by 1, and updates `sorted_pos`
    /// in `level_slab` for all shifted levels.
    fn insert_at(
        &mut self,
        pos: usize,
        mut level: PriceLevel,
        level_slab: &mut SlabAllocator<'arena, PriceLevel>,
    ) -> Result<(), BookError> {
        if self.len >= self.cap {
            return Err(BookError::LevelCapacityExceeded);
        }
        debug_assert!(pos <= self.len);

        let shift_count = self.len - pos;
        level.sorted_pos = pos as u32;

        // SAFETY: `self.len < self.cap`, so shifting `shift_count` elements right by 1 stays in bounds.
        unsafe {
            let base = self.ptr.as_ptr();
            if shift_count > 0 {
                ptr::copy(base.add(pos), base.add(pos + 1), shift_count);
            }
            ptr::write(base.add(pos), level);
        }
        self.len += 1;

        // Synchronize `sorted_pos` for shifted levels in both flat array and level slab.
        let slice = self.as_mut_slice();
        for (idx, shifted) in slice.iter_mut().enumerate().skip(pos + 1) {
            shifted.sorted_pos = idx as u32;
            if let Some(slab_lvl) = level_slab.get_mut(shifted.slab_idx) {
                slab_lvl.sorted_pos = idx as u32;
            }
        }

        Ok(())
    }

    /// Removes the level at `pos`, shifting `[pos + 1..len]` left by 1, and updates `sorted_pos`
    /// in `level_slab` for all shifted levels.
    fn remove_at(
        &mut self,
        pos: usize,
        level_slab: &mut SlabAllocator<'arena, PriceLevel>,
    ) -> PriceLevel {
        debug_assert!(pos < self.len);
        let shift_count = self.len - pos - 1;

        // SAFETY: `pos < self.len <= self.cap`.
        let removed = unsafe {
            let base = self.ptr.as_ptr();
            let val = ptr::read(base.add(pos));
            if shift_count > 0 {
                ptr::copy(base.add(pos + 1), base.add(pos), shift_count);
            }
            val
        };
        self.len -= 1;

        let slice = self.as_mut_slice();
        for (idx, shifted) in slice.iter_mut().enumerate().skip(pos) {
            shifted.sorted_pos = idx as u32;
            if let Some(slab_lvl) = level_slab.get_mut(shifted.slab_idx) {
                slab_lvl.sorted_pos = idx as u32;
            }
        }

        removed
    }

    /// O(1) mirror sync of a modified `PriceLevel` into the contiguous flat array.
    #[inline(always)]
    fn sync_level(&mut self, level: &PriceLevel) {
        let pos = level.sorted_pos as usize;
        debug_assert!(pos < self.len);
        // SAFETY: `sorted_pos` is maintained strictly `< self.len` by `insert_at`/`remove_at`.
        unsafe {
            *self.ptr.as_ptr().add(pos) = *level;
        }
    }
}

/// Deterministic, zero-allocation L3 Limit Order Book supporting 100,000+ active orders per symbol.
pub struct LimitOrderBook<'arena> {
    symbol_id: SymbolId,
    order_slab: SlabAllocator<'arena, OrderNode>,
    level_slab: SlabAllocator<'arena, PriceLevel>,
    order_map: OrderMap<'arena>,
    bids: FlatLevelSide<'arena>,
    asks: FlatLevelSide<'arena>,
    best_bid: Option<Price>,
    best_ask: Option<Price>,
}

impl<'arena> LimitOrderBook<'arena> {
    /// Allocates all slabs, flat sorted level arrays, and the Robin Hood `OrderMap` inside `arena`.
    /// Must be called during `SimPhase::Init`.
    pub fn new_in(arena: &'arena ArenaMemory, config: OrderBookConfig) -> Result<Self, BookError> {
        let total_levels = config
            .max_levels_per_side
            .checked_mul(2)
            .ok_or(MemError::ArithmeticOverflow)?;

        let order_slab = SlabAllocator::new_in(arena, config.max_orders)?;
        let level_slab = SlabAllocator::new_in(arena, total_levels)?;
        let order_map = OrderMap::new_in(arena, config.max_orders as usize)?;
        let bids = FlatLevelSide::new_in(arena, config.max_levels_per_side as usize, true)?;
        let asks = FlatLevelSide::new_in(arena, config.max_levels_per_side as usize, false)?;

        Ok(Self {
            symbol_id: config.symbol_id,
            order_slab,
            level_slab,
            order_map,
            bids,
            asks,
            best_bid: None,
            best_ask: None,
        })
    }

    #[inline]
    #[must_use]
    pub const fn symbol_id(&self) -> SymbolId {
        self.symbol_id
    }

    #[inline]
    #[must_use]
    pub const fn best_bid(&self) -> Option<Price> {
        self.best_bid
    }

    #[inline]
    #[must_use]
    pub const fn best_ask(&self) -> Option<Price> {
        self.best_ask
    }

    #[inline]
    #[must_use]
    pub fn best_bid_level(&self) -> Option<&PriceLevel> {
        self.bids.best()
    }

    #[inline]
    #[must_use]
    pub fn best_ask_level(&self) -> Option<&PriceLevel> {
        self.asks.best()
    }

    #[inline]
    #[must_use]
    pub fn active_order_count(&self) -> u32 {
        self.order_slab.len()
    }

    #[inline]
    #[must_use]
    pub fn active_level_count(&self) -> u32 {
        self.level_slab.len()
    }

    #[inline]
    #[must_use]
    pub fn bid_levels(&self) -> &[PriceLevel] {
        self.bids.as_slice()
    }

    #[inline]
    #[must_use]
    pub fn ask_levels(&self) -> &[PriceLevel] {
        self.asks.as_slice()
    }

    #[inline]
    #[must_use]
    pub fn get_order(&self, order_id: OrderId) -> Option<&OrderNode> {
        let idx = self.order_map.get(order_id)?;
        self.order_slab.get(idx)
    }

    /// Sweeps up to `max_levels` contiguous sorted levels on `side` using C++20 AVX-512
    /// (`avx512_scan_levels_and_vwap`) with automatic scalar Rust fallback.
    #[inline]
    pub fn scan_side_vwap(
        &self,
        side: Side,
        max_levels: usize,
        out_cum_depth: Option<&mut [Qty]>,
    ) -> VwapScanResult {
        let levels = match side {
            Side::Bid => self.bids.as_slice(),
            Side::Ask => self.asks.as_slice(),
        };
        let n = max_levels.min(levels.len());
        let out_slice = out_cum_depth.map(|s| &mut s[..n]);
        scan_levels_and_vwap(&levels[..n], out_slice)
    }

    #[inline(always)]
    fn refresh_bbo(&mut self) {
        self.best_bid = self.bids.best().map(|l| l.price);
        self.best_ask = self.asks.best().map(|l| l.price);
    }

    /// Submits a limit order. Any quantity crossing the opposing book matches immediately in
    /// strict price-time (FIFO) order; remaining quantity rests at `price` preserving `best_bid < best_ask`.
    pub fn add_limit_order(
        &mut self,
        order_id: OrderId,
        side: Side,
        price: Price,
        qty: Qty,
        ts: TimestampNs,
        fills_out: &mut [FillRecord],
    ) -> Result<AddOutcome, BookError> {
        if qty.raw() <= 0 {
            return Err(BookError::InvalidQty);
        }
        if self.order_map.get(order_id).is_some() {
            return Err(BookError::DuplicateOrderId(order_id));
        }

        let mut remaining = qty.raw();
        let mut filled = 0i64;
        let mut fill_count = 0usize;

        // 1. Price-time priority matching against opposing side when crossing.
        while remaining > 0 {
            let opp_best = match side {
                Side::Bid => self.asks.best().copied(),
                Side::Ask => self.bids.best().copied(),
            };
            let Some(opp_lvl) = opp_best else {
                break;
            };
            let crosses = match side {
                Side::Bid => price >= opp_lvl.price,
                Side::Ask => price <= opp_lvl.price,
            };
            if !crosses {
                break;
            }

            let resting_idx = opp_lvl.head_order;
            debug_assert_ne!(resting_idx, NO_INDEX);

            let (resting_id, resting_qty) = {
                let node = self
                    .order_slab
                    .get(resting_idx)
                    .expect("head_order must be occupied");
                (node.order_id, node.qty.raw())
            };

            let trade_qty = remaining.min(resting_qty);
            let resting_full = trade_qty == resting_qty;

            if fill_count < fills_out.len() {
                fills_out[fill_count] = FillRecord {
                    resting_order_id: resting_id,
                    aggressive_order_id: order_id,
                    exec_price: opp_lvl.price,
                    exec_qty: Qty::from_raw(trade_qty),
                    ts,
                    aggressive_side: side as u8,
                    resting_fully_filled: resting_full as u8,
                    _pad: [0u8; 22],
                };
            }
            fill_count += 1;
            filled = filled.saturating_add(trade_qty);
            remaining -= trade_qty;

            if resting_full {
                self.remove_order_by_index(resting_idx);
            } else {
                self.reduce_order_qty_by_index(resting_idx, trade_qty);
            }
        }

        // 2. Rest any remaining leaves passively on `side`.
        let mut resting_slab_idx = None;
        if remaining > 0 {
            if self.order_slab.is_full() {
                return Err(BookError::OrderCapacityExceeded);
            }

            let level_idx = self.get_or_create_level(side, price)?;
            let tail_prev = self
                .level_slab
                .get(level_idx)
                .expect("level must exist")
                .tail_order;

            let node = OrderNode {
                order_id,
                price,
                qty: Qty::from_raw(remaining),
                entry_ts: ts,
                prev_order: tail_prev,
                next_order: NO_INDEX,
                level_idx,
                side,
                _pad: [0u8; 19],
            };

            let order_idx = self
                .order_slab
                .alloc(node)
                .map_err(|_| BookError::OrderCapacityExceeded)?;

            match self.order_map.insert(order_id, order_idx) {
                Ok(true) => {}
                Ok(false) => {
                    let _ = self.order_slab.free(order_idx);
                    return Err(BookError::DuplicateOrderId(order_id));
                }
                Err(()) => {
                    let _ = self.order_slab.free(order_idx);
                    return Err(BookError::OrderCapacityExceeded);
                }
            }

            // O(1) FIFO tail insertion into intrusive doubly-linked list.
            if tail_prev != NO_INDEX {
                let prev_node = self
                    .order_slab
                    .get_mut(tail_prev)
                    .expect("tail_prev must exist");
                prev_node.next_order = order_idx;
            }

            let updated_level = {
                let lvl = self
                    .level_slab
                    .get_mut(level_idx)
                    .expect("level must exist");
                if lvl.head_order == NO_INDEX {
                    lvl.head_order = order_idx;
                }
                lvl.tail_order = order_idx;
                lvl.order_count += 1;
                lvl.total_qty = Qty::from_raw(lvl.total_qty.raw().saturating_add(remaining));
                *lvl
            };

            match side {
                Side::Bid => self.bids.sync_level(&updated_level),
                Side::Ask => self.asks.sync_level(&updated_level),
            }
            self.refresh_bbo();
            resting_slab_idx = Some(order_idx);
        }

        Ok(AddOutcome {
            filled_qty: Qty::from_raw(filled),
            leaves_qty: Qty::from_raw(remaining),
            fill_count,
            resting_slab_idx,
        })
    }

    /// O(1) full or partial cancellation of a resting order by `OrderId`.
    /// Passing `cancel_qty = None` or `cancel_qty >= order.qty` deletes the order completely.
    pub fn cancel_order(
        &mut self,
        order_id: OrderId,
        cancel_qty: Option<Qty>,
    ) -> Result<ReduceOutcome, BookError> {
        let order_idx = self
            .order_map
            .get(order_id)
            .ok_or(BookError::OrderNotFound(order_id))?;

        let (cur_qty, price, side) = {
            let node = self
                .order_slab
                .get(order_idx)
                .expect("mapped order must be occupied");
            (node.qty.raw(), node.price, node.side)
        };

        let dec = match cancel_qty {
            None => cur_qty,
            Some(q) => {
                if q.raw() <= 0 {
                    return Err(BookError::InvalidQty);
                }
                q.raw().min(cur_qty)
            }
        };

        if dec >= cur_qty {
            self.remove_order_by_index(order_idx);
            Ok(ReduceOutcome {
                reduced_qty: Qty::from_raw(cur_qty),
                remaining_qty: Qty::ZERO,
                price,
                side: side as u8,
                removed_order: true,
            })
        } else {
            self.reduce_order_qty_by_index(order_idx, dec);
            Ok(ReduceOutcome {
                reduced_qty: Qty::from_raw(dec),
                remaining_qty: Qty::from_raw(cur_qty - dec),
                price,
                side: side as u8,
                removed_order: false,
            })
        }
    }

    /// O(1) passive execution against a resting order (e.g., ITCH `'E'` / `'C'` feed replay).
    #[inline]
    pub fn execute_order(
        &mut self,
        order_id: OrderId,
        exec_qty: Qty,
    ) -> Result<ReduceOutcome, BookError> {
        if exec_qty.raw() <= 0 {
            return Err(BookError::InvalidQty);
        }
        self.cancel_order(order_id, Some(exec_qty))
    }

    /// Modifies a resting order's price and/or quantity.
    /// - Same price, same ID, and `new_qty <= old_qty`: O(1) in-place update preserving FIFO priority.
    /// - Otherwise: deterministic cancel-and-replace (loses priority and crosses opposing book if marketable).
    pub fn modify_order(
        &mut self,
        orig_order_id: OrderId,
        new_order_id: OrderId,
        new_price: Price,
        new_qty: Qty,
        ts: TimestampNs,
        fills_out: &mut [FillRecord],
    ) -> Result<AddOutcome, BookError> {
        if new_qty.raw() <= 0 {
            return Err(BookError::InvalidQty);
        }

        let order_idx = self
            .order_map
            .get(orig_order_id)
            .ok_or(BookError::OrderNotFound(orig_order_id))?;

        if new_order_id != orig_order_id && self.order_map.get(new_order_id).is_some() {
            return Err(BookError::DuplicateOrderId(new_order_id));
        }

        let (old_price, old_qty, side) = {
            let node = self
                .order_slab
                .get(order_idx)
                .expect("mapped order must be occupied");
            (node.price, node.qty.raw(), node.side)
        };

        // Fast O(1) in-place size reduction preserving time priority.
        if orig_order_id == new_order_id && new_price == old_price && new_qty.raw() <= old_qty {
            let dec = old_qty - new_qty.raw();
            if dec > 0 {
                self.reduce_order_qty_by_index(order_idx, dec);
            }
            return Ok(AddOutcome {
                filled_qty: Qty::ZERO,
                leaves_qty: new_qty,
                fill_count: 0,
                resting_slab_idx: Some(order_idx),
            });
        }

        // Cancel original resting order, then submit replacement (handles crossing cleanly).
        self.remove_order_by_index(order_idx);
        self.add_limit_order(new_order_id, side, new_price, new_qty, ts, fills_out)
    }

    /// Finds an existing price level or allocates a new one from `level_slab` and inserts into the flat array.
    fn get_or_create_level(&mut self, side: Side, price: Price) -> Result<SlabIndex, BookError> {
        let flat = match side {
            Side::Bid => &mut self.bids,
            Side::Ask => &mut self.asks,
        };

        match flat.find_pos(price) {
            Ok(pos) => Ok(flat.as_slice()[pos].slab_idx),
            Err(insert_pos) => {
                if flat.len >= flat.cap || self.level_slab.is_full() {
                    return Err(BookError::LevelCapacityExceeded);
                }
                let placeholder = PriceLevel::new(price, side, NO_INDEX, insert_pos as u32);
                let slab_idx = self
                    .level_slab
                    .alloc(placeholder)
                    .map_err(|_| BookError::LevelCapacityExceeded)?;

                let level = PriceLevel::new(price, side, slab_idx, insert_pos as u32);
                if let Some(slot) = self.level_slab.get_mut(slab_idx) {
                    *slot = level;
                }

                if let Err(e) = flat.insert_at(insert_pos, level, &mut self.level_slab) {
                    let _ = self.level_slab.free(slab_idx);
                    return Err(e);
                }
                Ok(slab_idx)
            }
        }
    }

    /// O(1) quantity reduction on a live order (keeps order in its intrusive DLL slot).
    #[inline]
    fn reduce_order_qty_by_index(&mut self, order_idx: SlabIndex, dec_raw: i64) {
        let (level_idx, side) = {
            let node = self
                .order_slab
                .get_mut(order_idx)
                .expect("order_idx must be occupied");
            debug_assert!(dec_raw > 0 && dec_raw < node.qty.raw());
            node.qty = Qty::from_raw(node.qty.raw() - dec_raw);
            (node.level_idx, node.side)
        };

        let updated_level = {
            let lvl = self
                .level_slab
                .get_mut(level_idx)
                .expect("level_idx must be occupied");
            lvl.total_qty = Qty::from_raw(lvl.total_qty.raw() - dec_raw);
            *lvl
        };

        match side {
            Side::Bid => self.bids.sync_level(&updated_level),
            Side::Ask => self.asks.sync_level(&updated_level),
        }
    }

    /// O(1) intrusive doubly-linked list unlink, map deletion, slab release, and empty-level cleanup.
    fn remove_order_by_index(&mut self, order_idx: SlabIndex) {
        let node = *self
            .order_slab
            .get(order_idx)
            .expect("order_idx must be occupied");

        // Unlink from intrusive doubly-linked list in O(1).
        if node.prev_order != NO_INDEX {
            let prev = self
                .order_slab
                .get_mut(node.prev_order)
                .expect("prev_order must exist");
            prev.next_order = node.next_order;
        }
        if node.next_order != NO_INDEX {
            let next = self
                .order_slab
                .get_mut(node.next_order)
                .expect("next_order must exist");
            next.prev_order = node.prev_order;
        }

        let removed_from_map = self.order_map.remove(node.order_id);
        debug_assert_eq!(removed_from_map, Some(order_idx));
        self.order_slab
            .free(order_idx)
            .expect("order_idx must be freeable");

        // Update owning PriceLevel and remove it if empty.
        let (level_empty, updated_level) = {
            let lvl = self
                .level_slab
                .get_mut(node.level_idx)
                .expect("level_idx must be occupied");
            if lvl.head_order == order_idx {
                lvl.head_order = node.next_order;
            }
            if lvl.tail_order == order_idx {
                lvl.tail_order = node.prev_order;
            }
            lvl.order_count -= 1;
            lvl.total_qty = Qty::from_raw(lvl.total_qty.raw() - node.qty.raw());
            (lvl.order_count == 0, *lvl)
        };

        if level_empty {
            debug_assert_eq!(updated_level.total_qty, Qty::ZERO);
            debug_assert_eq!(updated_level.head_order, NO_INDEX);
            debug_assert_eq!(updated_level.tail_order, NO_INDEX);

            let pos = updated_level.sorted_pos as usize;
            match node.side {
                Side::Bid => {
                    self.bids.remove_at(pos, &mut self.level_slab);
                }
                Side::Ask => {
                    self.asks.remove_at(pos, &mut self.level_slab);
                }
            }
            self.level_slab
                .free(node.level_idx)
                .expect("empty level must be freeable");
            self.refresh_bbo();
        } else {
            match node.side {
                Side::Bid => self.bids.sync_level(&updated_level),
                Side::Ask => self.asks.sync_level(&updated_level),
            }
        }
    }

    /// Exhaustive structural audit verifying:
    /// 1. `best_bid < best_ask` when both sides are non-empty.
    /// 2. Strict descending bid sort and strict ascending ask sort.
    /// 3. Exact slab-to-flat-array level identity, intrusive DLL bidirectional linkage,
    ///     exact per-level volume and order-count sums, and global `OrderMap`/`SlabAllocator` parity.
    pub fn verify_invariants(&self) {
        assert_eq!(self.order_slab.len() as usize, self.order_map.len());
        assert_eq!(
            self.level_slab.len() as usize,
            self.bids.len + self.asks.len
        );

        assert_eq!(self.best_bid, self.bids.best().map(|l| l.price));
        assert_eq!(self.best_ask, self.asks.best().map(|l| l.price));

        if let (Some(bid), Some(ask)) = (self.best_bid, self.best_ask) {
            assert!(
                bid < ask,
                "CROSSED BOOK INVARIANT VIOLATED: best_bid={bid:?} >=
best_ask={ask:?}"
            );
        }

        let mut total_orders_seen = 0u32;

        for (is_bid, side_enum, levels) in [
            (true, Side::Bid, self.bids.as_slice()),
            (false, Side::Ask, self.asks.as_slice()),
        ] {
            for (pos, lvl) in levels.iter().enumerate() {
                assert_eq!(lvl.sorted_pos as usize, pos);
                assert_eq!(lvl.side, side_enum as u8);
                assert!(lvl.order_count > 0);
                assert!(lvl.total_qty.raw() > 0);

                // Verify strict price sorting across contiguous flat array.
                if pos > 0 {
                    let prev_price = levels[pos - 1].price;
                    let ord = prev_price.cmp(&lvl.price);
                    if is_bid {
                        assert_eq!(
                            ord,
                            Ordering::Greater,
                            "bids not
strictly descending"
                        );
                    } else {
                        assert_eq!(
                            ord,
                            Ordering::Less,
                            "asks not
strictly ascending"
                        );
                    }
                }

                // Verify slab mirror matches flat array bit-for-bit.
                let slab_lvl = self
                    .level_slab
                    .get(lvl.slab_idx)
                    .expect("flat level must exist in level_slab");
                assert_eq!(slab_lvl, lvl);

                // Walk intrusive doubly-linked list head -> tail and verify exact volume sum.
                let mut cur = lvl.head_order;
                let mut prev = NO_INDEX;
                let mut sum_qty = 0i64;
                let mut count = 0u32;

                while cur != NO_INDEX {
                    let node = self
                        .order_slab
                        .get(cur)
                        .expect("intrusive node must be occupied");
                    assert_eq!(node.prev_order, prev);
                    assert_eq!(node.level_idx, lvl.slab_idx);
                    assert_eq!(node.price, lvl.price);
                    assert_eq!(node.side, side_enum);
                    assert!(node.qty.raw() > 0);
                    assert_eq!(self.order_map.get(node.order_id), Some(cur));

                    sum_qty += node.qty.raw();
                    count += 1;
                    prev = cur;
                    cur = node.next_order;
                }

                assert_eq!(prev, lvl.tail_order, "DLL tail mismatch");
                assert_eq!(
                    count, lvl.order_count,
                    "level order_count
mismatch"
                );
                assert_eq!(
                    sum_qty,
                    lvl.total_qty.raw(),
                    "level
total_qty sum mismatch"
                );

                total_orders_seen += count;
            }
        }

        assert_eq!(total_orders_seen, self.order_slab.len());
    }
}
