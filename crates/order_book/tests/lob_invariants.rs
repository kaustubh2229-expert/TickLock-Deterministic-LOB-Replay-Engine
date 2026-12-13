use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use mem_infra::{enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory, CACHE_LINE_SIZE};
use order_book::{scan_levels_and_vwap_scalar, FillRecord, LimitOrderBook, OrderBookConfig};

mem_infra::install_alloc_guard!();

#[inline(always)]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[test]
fn fifo_priority_mid_queue_cancel_and_crossing_match() {
    let cfg = OrderBookConfig {
        symbol_id: SymbolId(1),
        max_orders: 1024,
        max_levels_per_side: 256,
    };
    let arena = ArenaMemory::new(ArenaConfig::new(cfg.required_arena_bytes())).expect("arena");
    let mut book = LimitOrderBook::new_in(&arena, cfg).expect("book");
    let mut fills = [FillRecord::default(); 16];

    let p100 = Price::from_whole(100).unwrap();
    let p101 = Price::from_whole(101).unwrap();

    // Insert 3 asks at $101 in FIFO order: IDs 1, 2, 3 (10, 20, 30 shares).
    book.add_limit_order(
        OrderId(1),
        Side::Ask,
        p101,
        Qty::from_whole(10).unwrap(),
        TimestampNs(1),
        &mut fills,
    )
    .unwrap();
    book.add_limit_order(
        OrderId(2),
        Side::Ask,
        p101,
        Qty::from_whole(20).unwrap(),
        TimestampNs(2),
        &mut fills,
    )
    .unwrap();
    book.add_limit_order(
        OrderId(3),
        Side::Ask,
        p101,
        Qty::from_whole(30).unwrap(),
        TimestampNs(3),
        &mut fills,
    )
    .unwrap();

    // Mid-queue full cancel of OrderId(2).
    let cx = book.cancel_order(OrderId(2), None).unwrap();
    assert!(cx.removed_order);
    assert_eq!(
        book.best_ask_level().unwrap().total_qty,
        Qty::from_whole(40).unwrap()
    );
    assert_eq!(book.best_ask_level().unwrap().order_count, 2);

    // In-place size decrease on OrderId(1): 10 -> 6 (preserves front-of-queue FIFO priority).
    book.modify_order(
        OrderId(1),
        OrderId(1),
        p101,
        Qty::from_whole(6).unwrap(),
        TimestampNs(4),
        &mut fills,
    )
    .unwrap();
    assert_eq!(
        book.best_ask_level().unwrap().total_qty,
        Qty::from_whole(36).unwrap()
    );

    // Aggressive Bid for 15 @ $101 must fill OrderId(1) (6) first, then OrderId(3) (9), leaving 21 on OrderId(3).
    let res = book
        .add_limit_order(
            OrderId(10),
            Side::Bid,
            p101,
            Qty::from_whole(15).unwrap(),
            TimestampNs(5),
            &mut fills,
        )
        .unwrap();
    assert_eq!(res.fill_count, 2);
    assert_eq!(res.filled_qty, Qty::from_whole(15).unwrap());
    assert_eq!(res.leaves_qty, Qty::ZERO);
    assert_eq!(fills[0].resting_order_id, OrderId(1));
    assert_eq!(fills[0].exec_qty, Qty::from_whole(6).unwrap());
    assert_eq!(fills[1].resting_order_id, OrderId(3));
    assert_eq!(fills[1].exec_qty, Qty::from_whole(9).unwrap());

    // Resting passive bid at $100 -> best_bid(100) < best_ask(101).
    book.add_limit_order(
        OrderId(11),
        Side::Bid,
        p100,
        Qty::from_whole(50).unwrap(),
        TimestampNs(6),
        &mut fills,
    )
    .unwrap();
    assert_eq!(book.best_bid(), Some(p100));
    assert_eq!(book.best_ask(), Some(p101));
    assert_eq!(
        book.get_order(OrderId(3)).unwrap().qty,
        Qty::from_whole(21).unwrap()
    );
    book.verify_invariants();
}

#[test]
fn supports_100k_plus_active_orders_and_simd_vwap_parity() {
    const ACTIVE_TARGET: u64 = 105_000;
    let cfg = OrderBookConfig::default_for_symbol(SymbolId(7));
    let arena = ArenaMemory::new(ArenaConfig::new(cfg.required_arena_bytes())).expect("arena");
    let mut book = LimitOrderBook::new_in(&arena, cfg).expect("book");
    let mut fills = [FillRecord::default(); 8];
    let mut depth_simd = [Qty::ZERO; 512];
    let mut depth_scalar = [Qty::ZERO; 512];

    let _running = enter_running_scope();
    let before = snapshot_stats();

    // Populate 52,500 bids below 500.00 and 52,500 asks above 500.00 across 256 levels per side.
    for i in 0..ACTIVE_TARGET {
        let is_bid = (i & 1) == 0;
        let offset_ticks = ((i / 2) % 256) as i64;
        let (side, price_raw) = if is_bid {
            (Side::Bid, 49_999_000_000 - offset_ticks * 1_000_000)
        } else {
            (Side::Ask, 50_001_000_000 + offset_ticks * 1_000_000)
        };
        let qty = Qty::from_raw((((i % 50) + 1) as i64) * SCALE_FACTOR);
        book.add_limit_order(
            OrderId(i + 1),
            side,
            Price::from_raw(price_raw),
            qty,
            TimestampNs(i * 10),
            &mut fills,
        )
        .expect("insert resting order");
    }

    assert_eq!(book.active_order_count(), ACTIVE_TARGET as u32);
    assert_eq!(book.bid_levels().len(), 256);
    assert_eq!(book.ask_levels().len(), 256);

    // Compare AVX-512 / dispatched scan against bit-exact scalar fallback on both sides.
    for side in [Side::Bid, Side::Ask] {
        let simd_res = book.scan_side_vwap(side, 256, Some(&mut depth_simd[..256]));
        let slice = match side {
            Side::Bid => book.bid_levels(),
            Side::Ask => book.ask_levels(),
        };
        let scalar_res = scan_levels_and_vwap_scalar(slice, Some(&mut depth_scalar[..256]));

        assert_eq!(simd_res.cumulative_qty, scalar_res.cumulative_qty);
        assert_eq!(simd_res.vwap_price, scalar_res.vwap_price);
        assert_eq!(
            simd_res.total_notional_i128(),
            scalar_res.total_notional_i128()
        );
        assert_eq!(simd_res.levels_scanned, 256);
        assert_eq!(&depth_simd[..256], &depth_scalar[..256]);
    }

    book.verify_invariants();

    let after = snapshot_stats();
    assert_eq!(
        after.allocs, before.allocs,
        "heap allocation during
105k LOB build"
    );
    assert_eq!(
        after.deallocs, before.deallocs,
        "heap deallocation
during 105k LOB build"
    );
    assert_eq!(after.violations, 0);
    drop(_running);
}

#[test]
fn stress_1m_randomized_events_invariants_and_zero_heap() {
    const TOTAL_EVENTS: u64 = 1_000_000;
    const MAX_TRACKED: usize = 65_536;
    const TICK_RAW: i64 = 1_000_000; // $0.01 at 10^-8 scale

    let cfg = OrderBookConfig {
        symbol_id: SymbolId(42),
        max_orders: 1_048_576,
        max_levels_per_side: 4_096,
    };

    // Allocate both the LOB and the test's active-OrderId ring tracker inside one ArenaMemory (zero heap).
    let total_arena_bytes =
        cfg.required_arena_bytes() + MAX_TRACKED * core::mem::size_of::<OrderId>() + 4096;
    let arena = ArenaMemory::new(ArenaConfig::new(total_arena_bytes)).expect("arena");
    let mut book = LimitOrderBook::new_in(&arena, cfg).expect("book");

    let tracked_ptr = arena
        .alloc_zeroed_array::<OrderId, CACHE_LINE_SIZE>(MAX_TRACKED)
        .expect("tracked array");
    // SAFETY: Exclusively owned arena slice of `MAX_TRACKED` `OrderId` elements.
    let tracked: &mut [OrderId] =
        unsafe { core::slice::from_raw_parts_mut(tracked_ptr.as_ptr(), MAX_TRACKED) };
    let mut tracked_len: usize = 0;

    let mut fills = [FillRecord::default(); 64];
    let mut rng = 0xA5A5_5A5A_1234_5678u64;
    let mut next_order_id = 1u64;
    let mut mid_ticks: i64 = 100_000; // $1,000.00

    let _running = enter_running_scope();
    let before = snapshot_stats();

    for step in 0..TOTAL_EVENTS {
        let r = splitmix64(&mut rng);

        // Gentle random walk of synthetic reference mid-price to stress level birth/death & crossing.
        if (step & 1023) == 0 {
            let drift = ((r % 5) as i64) - 2;
            mid_ticks = (mid_ticks + drift).clamp(50_000, 150_000);
        }

        // Choose operation: ~45% Add, ~20% Modify, ~20% Cancel, ~15% Passive Execute
        let op = if tracked_len < 200 {
            0
        } else if tracked_len >= MAX_TRACKED - 4 {
            2
        } else {
            (r % 20) as u8
        };

        match op {
            0..=8 => {
                // Add Limit Order (mostly passive within +/- 80 ticks, occasionally crossing by 1-3 ticks)
                let side = if (r & 0x100) == 0 {
                    Side::Bid
                } else {
                    Side::Ask
                };
                let spread_offset = ((r >> 16) % 80) as i64;
                let aggressive = ((r >> 24) & 31) == 0;
                let price_ticks = match (side, aggressive) {
                    (Side::Bid, false) => mid_ticks - 1 - spread_offset,
                    (Side::Bid, true) => mid_ticks + ((r >> 29) % 3) as i64,
                    (Side::Ask, false) => mid_ticks + 1 + spread_offset,
                    (Side::Ask, true) => mid_ticks - ((r >> 29) % 3) as i64,
                };
                let qty = Qty::from_raw((((r >> 32) % 500) as i64 + 1) * SCALE_FACTOR);
                let oid = OrderId(next_order_id);
                next_order_id += 1;

                let outcome = book
                    .add_limit_order(
                        oid,
                        side,
                        Price::from_raw(price_ticks * TICK_RAW),
                        qty,
                        TimestampNs(step * 50),
                        &mut fills,
                    )
                    .expect("add_limit_order failed");

                if outcome.resting_slab_idx.is_some() && tracked_len < MAX_TRACKED {
                    tracked[tracked_len] = oid;
                    tracked_len += 1;
                }
            }
            9..=12 => {
                // Modify existing order (either in-place size drop or full price/id replace)
                let pick = (r as usize) % tracked_len;
                let oid = tracked[pick];
                if let Some(existing) = book.get_order(oid).copied() {
                    let same_id_decrease = (r & 0x200) != 0 && existing.qty.raw() > SCALE_FACTOR;
                    if same_id_decrease {
                        let new_qty = Qty::from_raw(existing.qty.raw() - SCALE_FACTOR);
                        book.modify_order(
                            oid,
                            oid,
                            existing.price,
                            new_qty,
                            TimestampNs(step * 50),
                            &mut fills,
                        )
                        .expect("in-place modify");
                    } else {
                        let new_oid = OrderId(next_order_id);
                        next_order_id += 1;
                        let delta_ticks = (((r >> 16) % 11) as i64) - 5;
                        let new_price = Price::from_raw(
                            (existing.price.raw() / TICK_RAW + delta_ticks).max(1) * TICK_RAW,
                        );
                        let new_qty = Qty::from_raw((((r >> 28) % 300) as i64 + 1) * SCALE_FACTOR);

                        let outcome = book
                            .modify_order(
                                oid,
                                new_oid,
                                new_price,
                                new_qty,
                                TimestampNs(step * 50),
                                &mut fills,
                            )
                            .expect("replace modify");

                        if outcome.resting_slab_idx.is_some() {
                            tracked[pick] = new_oid;
                        } else {
                            tracked_len -= 1;
                            tracked[pick] = tracked[tracked_len];
                        }
                    }
                } else {
                    // Already filled by an earlier crossing order; swap-remove stale handle.
                    tracked_len -= 1;
                    tracked[pick] = tracked[tracked_len];
                }
            }
            13..=16 => {
                // Cancel (50% full delete, 50% partial cancel)
                let pick = (r as usize) % tracked_len;
                let oid = tracked[pick];
                let partial = if (r & 0x400) != 0 {
                    Some(Qty::from_raw((((r >> 20) % 50) as i64 + 1) * SCALE_FACTOR))
                } else {
                    None
                };
                match book.cancel_order(oid, partial) {
                    Ok(res) if res.removed_order => {
                        tracked_len -= 1;
                        tracked[pick] = tracked[tracked_len];
                    }
                    Ok(_) => {}
                    Err(_) => {
                        tracked_len -= 1;
                        tracked[pick] = tracked[tracked_len];
                    }
                }
            }
            _ => {
                // Passive execute against a resting order
                let pick = (r as usize) % tracked_len;
                let oid = tracked[pick];
                let exec_qty = Qty::from_raw((((r >> 20) % 100) as i64 + 1) * SCALE_FACTOR);
                match book.execute_order(oid, exec_qty) {
                    Ok(res) if res.removed_order => {
                        tracked_len -= 1;
                        tracked[pick] = tracked[tracked_len];
                    }
                    Ok(_) => {}
                    Err(_) => {
                        tracked_len -= 1;
                        tracked[pick] = tracked[tracked_len];
                    }
                }
            }
        }

        // Fast continuous top-of-book invariant check on every single event.
        if let (Some(b), Some(a)) = (book.best_bid(), book.best_ask()) {
            assert!(
                b < a,
                "crossed book at step {step}: bid={b:?},
ask={a:?}"
            );
        }

        // Periodic deep structural & SIMD/scalar VWAP parity audit every 50,000 events.
        if (step + 1) % 50_000 == 0 {
            book.verify_invariants();
            let bid_vwap = book.scan_side_vwap(Side::Bid, 32, None);
            let bid_scalar = scan_levels_and_vwap_scalar(
                &book.bid_levels()[..32.min(book.bid_levels().len())],
                None,
            );
            assert_eq!(bid_vwap.cumulative_qty, bid_scalar.cumulative_qty);
            assert_eq!(bid_vwap.vwap_price, bid_scalar.vwap_price);
        }
    }

    // Final deep audit at 1,000,000 events.
    book.verify_invariants();

    let after = snapshot_stats();
    drop(_running);
    assert_eq!(
        after.allocs, before.allocs,
        "heap allocation during 1M LOB events"
    );
    assert_eq!(
        after.deallocs, before.deallocs,
        "heap deallocation
during 1M LOB events"
    );
    assert_eq!(after.violations, 0);
}
