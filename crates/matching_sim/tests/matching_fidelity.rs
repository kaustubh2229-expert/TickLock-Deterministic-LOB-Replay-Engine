use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use matching_sim::{
    FeeSchedule, FillMode, FillProbabilityBounds, IcebergConfig, LiquidityRole, MatchingSimulator,
    ProRata, SimConfig, StrategyFill, StrategyOrderId, SynthOrderStatus, TimeInForce,
};
use mem_infra::{enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory};
use order_book::{LimitOrderBook, OrderBookConfig};

mem_infra::install_alloc_guard!();

#[test]
fn matching_simulator_policy_is_compile_time_selectable() {
    let sym = SymbolId(99);
    let cfg = SimConfig::default_for_symbol(sym);
    let arena = ArenaMemory::new(ArenaConfig::new(cfg.required_arena_bytes())).expect("arena");
    let _sim =
        MatchingSimulator::<ProRata>::new_in_with_policy(&arena, cfg).expect("pro-rata simulator");
}

#[inline(always)]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[test]
fn exact_fifo_partial_fills_interleaved_cancels_and_maker_fees() {
    let sym = SymbolId(1);
    let book_cfg = OrderBookConfig {
        symbol_id: sym,
        max_orders: 1024,
        max_levels_per_side: 128,
    };
    let mut sim_cfg = SimConfig::default_for_symbol(sym);
    sim_cfg.max_strategy_orders = 256;
    sim_cfg.max_historical_orders = 1024;
    sim_cfg.fill_mode = FillMode::ExactFifo;
    // -2.0 bps maker rebate (-20_000 in 10^-8), +3.0 bps taker fee (+30_000 in 10^-8)
    sim_cfg.fees = FeeSchedule::from_tenths_bps(-20, 30);

    let arena = ArenaMemory::new(ArenaConfig::new(
        book_cfg.required_arena_bytes() + sim_cfg.required_arena_bytes(),
    ))
    .expect("arena");
    let mut book = LimitOrderBook::new_in(&arena, book_cfg).expect("book");
    let mut sim = MatchingSimulator::new_in(&arena, sim_cfg).expect("sim");
    let mut fills = [StrategyFill::default(); 16];

    let p100 = Price::from_whole(100).unwrap();
    let p101 = Price::from_whole(101).unwrap();

    // 1. Seed historical bids at $100: H1 (100 sh), H2 (200 sh) -> 300 sh ahead.
    // Also seed an ask at $101 so book has valid spread.
    sim.on_historical_add(
        &mut book,
        OrderId(1),
        Side::Bid,
        p100,
        Qty::from_whole(100).unwrap(),
        TimestampNs(10),
        &mut fills,
    )
    .unwrap();
    sim.on_historical_add(
        &mut book,
        OrderId(2),
        Side::Bid,
        p100,
        Qty::from_whole(200).unwrap(),
        TimestampNs(20),
        &mut fills,
    )
    .unwrap();
    sim.on_historical_add(
        &mut book,
        OrderId(3),
        Side::Ask,
        p101,
        Qty::from_whole(500).unwrap(),
        TimestampNs(25),
        &mut fills,
    )
    .unwrap();

    // 2. Strategy inserts resting bid S1 for 150 sh @ $100 at ts=30 (same numeric ID=1 as historical OrderId(1)
    // proving total namespace isolation!).
    let s1_id = StrategyOrderId(1);
    let submit = sim
        .submit_limit_order(
            &book,
            s1_id,
            Side::Bid,
            p100,
            Qty::from_whole(150).unwrap(),
            TimeInForce::Gtc,
            TimestampNs(30),
            &mut fills,
        )
        .unwrap();
    assert_eq!(submit.status, SynthOrderStatus::Resting);
    assert_eq!(submit.initial_qty_ahead, Qty::from_whole(300).unwrap());
    // Historical OrderId(1) in `book` must remain untouched.
    assert_eq!(
        book.get_order(OrderId(1)).unwrap().qty,
        Qty::from_whole(100).unwrap()
    );
    assert_eq!(
        book.best_bid_level().unwrap().total_qty,
        Qty::from_whole(300).unwrap()
    );

    // 3. Historical bid H4 (400 sh) arrives BEHIND S1 at ts=40.
    sim.on_historical_add(
        &mut book,
        OrderId(4),
        Side::Bid,
        p100,
        Qty::from_whole(400).unwrap(),
        TimestampNs(40),
        &mut fills,
    )
    .unwrap();
    let s1 = sim.get_strategy_order(s1_id).unwrap();
    assert_eq!(s1.qty_ahead, Qty::from_whole(300).unwrap());
    assert_eq!(s1.qty_behind, Qty::from_whole(400).unwrap());

    // 4. Historical cancel on H2 (AHEAD of S1) for 150 sh -> `qty_ahead` drops 300 -> 150, `qty_behind` stays 400.
    sim.on_historical_cancel(&mut book, OrderId(2), Some(Qty::from_whole(150).unwrap()))
        .unwrap();
    let s1 = sim.get_strategy_order(s1_id).unwrap();
    assert_eq!(s1.qty_ahead, Qty::from_whole(150).unwrap());
    assert_eq!(s1.qty_behind, Qty::from_whole(400).unwrap());

    // 5. Historical cancel on H4 (BEHIND S1) for 100 sh -> `qty_ahead` stays 150, `qty_behind` drops 400 -> 300.
    sim.on_historical_cancel(&mut book, OrderId(4), Some(Qty::from_whole(100).unwrap()))
        .unwrap();
    let s1 = sim.get_strategy_order(s1_id).unwrap();
    assert_eq!(s1.qty_ahead, Qty::from_whole(150).unwrap());
    assert_eq!(s1.qty_behind, Qty::from_whole(300).unwrap());

    // 6. Historical execution (ITCH 'E') hits H1 for 100 sh -> depletes `qty_ahead` 150 -> 50 (0 fills yet).
    let n1 = sim
        .on_historical_execute(
            &mut book,
            OrderId(1),
            Qty::from_whole(100).unwrap(),
            None,
            TimestampNs(50),
            &mut fills,
        )
        .unwrap();
    assert_eq!(n1, 0);
    let s1 = sim.get_strategy_order(s1_id).unwrap();
    assert_eq!(s1.qty_ahead, Qty::from_whole(50).unwrap());
    assert_eq!(s1.leaves_qty, Qty::from_whole(150).unwrap());

    // 7. Historical execution (ITCH 'E') hits H2 (50 sh) + let's execute 110 sh on H4 (behind us):
    // Wait: first H2 executes 50 sh -> clears remaining `qty_ahead` to 0 (0 fills yet).
    let n2 = sim
        .on_historical_execute(
            &mut book,
            OrderId(2),
            Qty::from_whole(50).unwrap(),
            None,
            TimestampNs(60),
            &mut fills,
        )
        .unwrap();
    assert_eq!(n2, 0);
    assert_eq!(sim.get_strategy_order(s1_id).unwrap().qty_ahead, Qty::ZERO);

    // 8. Historical execution of 60 sh hits $100 -> PARTIAL FILL of 60 sh on S1 (leaves 90 sh).
    // Notional = 60 * $100 = $6,000.00; maker rebate (-2 bps) = -$1.20 (-1_2000_0000 in 10^-8).
    let n3 = sim
        .on_historical_execute(
            &mut book,
            OrderId(4),
            Qty::from_whole(60).unwrap(),
            None,
            TimestampNs(70),
            &mut fills,
        )
        .unwrap();
    assert_eq!(n3, 1);
    assert_eq!(fills[0].strat_order_id, s1_id);
    assert_eq!(fills[0].exec_price, p100);
    assert_eq!(fills[0].exec_qty, Qty::from_whole(60).unwrap());
    assert_eq!(fills[0].leaves_qty, Qty::from_whole(90).unwrap());
    assert_eq!(fills[0].liquidity, LiquidityRole::Maker);
    assert_eq!(fills[0].is_complete, 0);
    assert_eq!(fills[0].fee_1e8, -120_000_000); // -$1.20 exact fixed-point rebate

    let s1 = sim.get_strategy_order(s1_id).unwrap();
    assert_eq!(s1.status, SynthOrderStatus::PartiallyFilled);
    assert_eq!(s1.filled_qty, Qty::from_whole(60).unwrap());
    assert_eq!(s1.leaves_qty, Qty::from_whole(90).unwrap());

    // 9. Second execution of 150 sh hits $100 -> completes remaining 90 sh on S1 and removes S1 from active set.
    // Notional = 90 * $100 = $9,000.00; maker rebate (-2 bps) = -$1.80 (-180_000_000 in 10^-8).
    let n4 = sim
        .on_historical_execute(
            &mut book,
            OrderId(4),
            Qty::from_whole(150).unwrap(),
            None,
            TimestampNs(80),
            &mut fills,
        )
        .unwrap();
    assert_eq!(n4, 1);
    assert_eq!(fills[0].exec_qty, Qty::from_whole(90).unwrap());
    assert_eq!(fills[0].leaves_qty, Qty::ZERO);
    assert_eq!(fills[0].is_complete, 1);
    assert_eq!(fills[0].fee_1e8, -180_000_000);

    assert_eq!(sim.active_strategy_order_count(), 0);
    assert!(sim.get_strategy_order(s1_id).is_none());
    assert_eq!(sim.metrics().maker_fills, 2);
    assert_eq!(sim.metrics().maker_volume, Qty::from_whole(150).unwrap());
    assert_eq!(sim.metrics().net_fees_1e8, -300_000_000); // -$3.00 total rebate

    sim.verify_invariants();
    book.verify_invariants();
}

#[test]
fn proportional_cancel_decay_without_exact_anchor() {
    let sym = SymbolId(2);
    let book_cfg = OrderBookConfig {
        symbol_id: sym,
        max_orders: 256,
        max_levels_per_side: 64,
    };
    let mut sim_cfg = SimConfig::default_for_symbol(sym);
    sim_cfg.max_strategy_orders = 64;
    sim_cfg.max_historical_orders = 256;
    sim_cfg.fill_mode = FillMode::ExactFifo;

    let arena = ArenaMemory::new(ArenaConfig::new(
        book_cfg.required_arena_bytes() + sim_cfg.required_arena_bytes(),
    ))
    .expect("arena");
    let mut book = LimitOrderBook::new_in(&arena, book_cfg).expect("book");
    let mut sim = MatchingSimulator::new_in(&arena, sim_cfg).expect("sim");
    let mut fills = [StrategyFill::default(); 8];

    let p50 = Price::from_whole(50).unwrap();

    // 300 ahead, then unanchored synthetic order, then 100 behind -> ratio ahead = 300 / 400 = 75%.
    sim.on_historical_add(
        &mut book,
        OrderId(10),
        Side::Bid,
        p50,
        Qty::from_whole(300).unwrap(),
        TimestampNs(1),
        &mut fills,
    )
    .unwrap();
    sim.submit_limit_order_proportional(
        &book,
        StrategyOrderId(99),
        Side::Bid,
        p50,
        Qty::from_whole(50).unwrap(),
        TimeInForce::Gtc,
        TimestampNs(2),
        &mut fills,
    )
    .unwrap();
    sim.on_historical_add(
        &mut book,
        OrderId(11),
        Side::Bid,
        p50,
        Qty::from_whole(100).unwrap(),
        TimestampNs(3),
        &mut fills,
    )
    .unwrap();

    // Cancel 80 sh -> proportional decay: 80 * 300 / 400 = 60 sh from ahead, 20 sh from behind.
    sim.on_historical_cancel(&mut book, OrderId(11), Some(Qty::from_whole(80).unwrap()))
        .unwrap();
    let s = sim.get_strategy_order(StrategyOrderId(99)).unwrap();
    assert_eq!(s.qty_ahead, Qty::from_whole(240).unwrap());
    assert_eq!(s.qty_behind, Qty::from_whole(80).unwrap());
}

#[test]
fn fill_mode_bounds_monotonicity_and_iceberg_replenishment() {
    fn run_with_mode(mode: FillMode) -> (Qty, Qty, u64) {
        let sym = SymbolId(3);
        let book_cfg = OrderBookConfig {
            symbol_id: sym,
            max_orders: 512,
            max_levels_per_side: 64,
        };
        let mut sim_cfg = SimConfig::default_for_symbol(sym);
        sim_cfg.max_strategy_orders = 64;
        sim_cfg.max_historical_orders = 512;
        sim_cfg.fill_mode = mode;
        sim_cfg.iceberg = IcebergConfig {
            initial_hidden_ratio_bps: 2_500, // 25% hidden reserve
            replenish_window_ns: 100_000,
            replenish_reserve_bps: 10_000,
            max_replenishments_per_order: 4,
        };
        sim_cfg.prob_bounds = FillProbabilityBounds {
            optimistic_bps: 10_000,
            exact_fifo_bps: 10_000,
            exact_fifo_p_trade_bps: 5_000,
            conservative_bps: 7_500,
        };

        let arena = ArenaMemory::new(ArenaConfig::new(
            book_cfg.required_arena_bytes() + sim_cfg.required_arena_bytes(),
        ))
        .expect("arena");
        let mut book = LimitOrderBook::new_in(&arena, book_cfg).expect("book");
        let mut sim = MatchingSimulator::new_in(&arena, sim_cfg).expect("sim");
        let mut fills = [StrategyFill::default(); 8];

        let p200 = Price::from_whole(200).unwrap();

        // Resting 200 sh ahead (H1=100, H2=100) -> 50 sh initial hidden reserve in ExactFifo/ Conservative.
        sim.on_historical_add(
            &mut book,
            OrderId(1),
            Side::Ask,
            p200,
            Qty::from_whole(100).unwrap(),
            TimestampNs(1_000),
            &mut fills,
        )
        .unwrap();
        sim.on_historical_add(
            &mut book,
            OrderId(2),
            Side::Ask,
            p200,
            Qty::from_whole(100).unwrap(),
            TimestampNs(2_000),
            &mut fills,
        )
        .unwrap();

        sim.submit_limit_order(
            &book,
            StrategyOrderId(7),
            Side::Ask,
            p200,
            Qty::from_whole(100).unwrap(),
            TimeInForce::Gtc,
            TimestampNs(3_000),
            &mut fills,
        )
        .unwrap();

        // H3 (100 sh) joins behind us, then cancels 80 sh.
        sim.on_historical_add(
            &mut book,
            OrderId(3),
            Side::Ask,
            p200,
            Qty::from_whole(100).unwrap(),
            TimestampNs(4_000),
            &mut fills,
        )
        .unwrap();
        sim.on_historical_cancel(&mut book, OrderId(3), Some(Qty::from_whole(80).unwrap()))
            .unwrap();

        // H1 fully executes (100 sh) at ts=5_000, followed 10us later by H4 (100 sh) at $200 -> iceberg replenishment!
        sim.on_historical_execute(
            &mut book,
            OrderId(1),
            Qty::from_whole(100).unwrap(),
            None,
            TimestampNs(5_000),
            &mut fills,
        )
        .unwrap();
        sim.on_historical_add(
            &mut book,
            OrderId(4),
            Side::Ask,
            p200,
            Qty::from_whole(100).unwrap(),
            TimestampNs(15_000),
            &mut fills,
        )
        .unwrap();

        // Dark/hidden 'P' trade of 90 sh prints at $200.
        sim.on_historical_trade(
            Some(Side::Ask),
            p200,
            Qty::from_whole(90).unwrap(),
            TimestampNs(20_000),
            &mut fills,
        );

        // Final lit execution of 100 sh hits H2.
        sim.on_historical_execute(
            &mut book,
            OrderId(2),
            Qty::from_whole(100).unwrap(),
            None,
            TimestampNs(25_000),
            &mut fills,
        )
        .unwrap();
        let rem_ahead = sim
            .get_strategy_order(StrategyOrderId(7))
            .map_or(Qty::ZERO, |o| o.qty_ahead);
        (
            sim.metrics().maker_volume,
            rem_ahead,
            sim.metrics().iceberg_replenishments_detected,
        )
    }

    let (fill_cons, _, ice_cons) = run_with_mode(FillMode::Conservative);
    let (fill_exact, _, ice_exact) = run_with_mode(FillMode::ExactFifo);
    let (fill_opt, _, ice_opt) = run_with_mode(FillMode::Optimistic);

    assert_eq!(ice_cons, 1);
    assert_eq!(ice_exact, 1);
    assert_eq!(ice_opt, 1);

    assert!(
        fill_cons <= fill_exact && fill_exact <= fill_opt,
        "monotonic fill bound violated: cons={fill_cons:?}, exact={fill_exact:?}, opt={fill_opt:?}"
    );
    assert!(fill_opt.raw() > fill_cons.raw());
}

#[test]
fn market_order_sweep_taker_fees_without_mutating_historical_book() {
    let sym = SymbolId(5);
    let book_cfg = OrderBookConfig {
        symbol_id: sym,
        max_orders: 256,
        max_levels_per_side: 64,
    };
    let mut sim_cfg = SimConfig::default_for_symbol(sym);
    sim_cfg.max_strategy_orders = 64;
    sim_cfg.max_historical_orders = 256;
    sim_cfg.fees = FeeSchedule::from_tenths_bps(-15, 30); // +3.0 bps taker fee

    let arena = ArenaMemory::new(ArenaConfig::new(
        book_cfg.required_arena_bytes() + sim_cfg.required_arena_bytes(),
    ))
    .expect("arena");
    let mut book = LimitOrderBook::new_in(&arena, book_cfg).expect("book");
    let mut sim = MatchingSimulator::new_in(&arena, sim_cfg).expect("sim");
    let mut fills = [StrategyFill::default(); 8];

    let p100 = Price::from_whole(100).unwrap();
    let p101 = Price::from_whole(101).unwrap();

    sim.on_historical_add(
        &mut book,
        OrderId(1),
        Side::Ask,
        p100,
        Qty::from_whole(40).unwrap(),
        TimestampNs(1),
        &mut fills,
    )
    .unwrap();
    sim.on_historical_add(
        &mut book,
        OrderId(2),
        Side::Ask,
        p101,
        Qty::from_whole(60).unwrap(),
        TimestampNs(2),
        &mut fills,
    )
    .unwrap();

    // Strategy sends a 70-share market Buy: sweeps 40 @ $100 ($4,000) + 30 @ $101 ($3,030).
    let res = sim
        .submit_market_order(
            &book,
            StrategyOrderId(500),
            Side::Bid,
            Qty::from_whole(70).unwrap(),
            TimestampNs(10),
            &mut fills,
        )
        .unwrap();

    assert_eq!(res.status, SynthOrderStatus::Filled);
    assert_eq!(res.fill_count, 2);
    assert_eq!(res.filled_qty, Qty::from_whole(70).unwrap());
    assert_eq!(fills[0].exec_price, p100);
    assert_eq!(fills[0].exec_qty, Qty::from_whole(40).unwrap());
    assert_eq!(fills[0].liquidity, LiquidityRole::Taker);
    // $4,000 * 3 bps = $1.20 = 120_000_000 in 10^-8
    assert_eq!(fills[0].fee_1e8, 120_000_000);

    assert_eq!(fills[1].exec_price, p101);
    assert_eq!(fills[1].exec_qty, Qty::from_whole(30).unwrap());
    // $3,030 * 3 bps = $0.9090 = 90_900_000 in 10^-8
    assert_eq!(fills[1].fee_1e8, 90_900_000);

    // Historical book must be completely untouched by synthetic market order sweep.
    assert_eq!(book.best_ask(), Some(p100));
    assert_eq!(
        book.best_ask_level().unwrap().total_qty,
        Qty::from_whole(40).unwrap()
    );
    assert_eq!(book.active_order_count(), 2);
}

#[test]
fn stress_200k_interleaved_replay_and_strategy_orders_zero_heap() {
    const STEPS: u64 = 200_000;
    const TICK: i64 = 1_000_000; // $0.01

    let sym = SymbolId(9);
    let book_cfg = OrderBookConfig {
        symbol_id: sym,
        max_orders: 65_536,
        max_levels_per_side: 2_048,
    };
    let mut sim_cfg = SimConfig::default_for_symbol(sym);
    sim_cfg.max_strategy_orders = 512;
    sim_cfg.max_historical_orders = 65_536;

    let arena = ArenaMemory::new(ArenaConfig::new(
        book_cfg.required_arena_bytes() + sim_cfg.required_arena_bytes(),
    ))
    .expect("arena");
    let mut book = LimitOrderBook::new_in(&arena, book_cfg).expect("book");
    let mut sim = MatchingSimulator::new_in(&arena, sim_cfg).expect("sim");

    let mut fills = [StrategyFill::default(); 32];
    let mut hist_ring = [OrderId(0); 1024];
    let mut hist_len = 0usize;
    let mut strat_ring = [StrategyOrderId(0); 64];
    let mut strat_len = 0usize;

    let mut rng = 0x55AA_F00D_1234_9876u64;
    let mut next_hist_id = 1u64;
    let mut next_strat_id = 1u64;
    let mut mid_ticks = 10_000i64; // $100.00

    let _running = enter_running_scope();
    let before = snapshot_stats();

    for step in 0..STEPS {
        let r = splitmix64(&mut rng);
        let ts = TimestampNs(step * 100);
        if (step & 511) == 0 {
            mid_ticks = (mid_ticks + ((r % 3) as i64 - 1)).clamp(5_000, 15_000);
        }

        match r % 10 {
            0..=3 => {
                // Historical Add
                let side = if (r & 0x100) == 0 {
                    Side::Bid
                } else {
                    Side::Ask
                };
                let offset = ((r >> 12) % 10) as i64;
                let price_ticks = if side == Side::Bid {
                    mid_ticks - 1 - offset
                } else {
                    mid_ticks + 1 + offset
                };
                let oid = OrderId(next_hist_id);
                next_hist_id += 1;
                let qty = Qty::from_raw((((r >> 20) % 200) as i64 + 1) * SCALE_FACTOR);
                sim.on_historical_add(
                    &mut book,
                    oid,
                    side,
                    Price::from_raw(price_ticks * TICK),
                    qty,
                    ts,
                    &mut fills,
                )
                .unwrap();
                if hist_len < hist_ring.len() {
                    hist_ring[hist_len] = oid;
                    hist_len += 1;
                }
            }
            4 | 5 if hist_len > 0 => {
                // Historical Cancel
                let pick = (r as usize) % hist_len;
                let oid = hist_ring[pick];
                sim.on_historical_cancel(&mut book, oid, None).unwrap();
                hist_len -= 1;
                hist_ring[pick] = hist_ring[hist_len];
            }
            6 | 7 if hist_len > 0 => {
                // Historical Execute ('E')
                let pick = (r as usize) % hist_len;
                let oid = hist_ring[pick];
                let q = Qty::from_raw((((r >> 16) % 100) as i64 + 1) * SCALE_FACTOR);
                sim.on_historical_execute(&mut book, oid, q, None, ts, &mut fills)
                    .unwrap();
                if book.get_order(oid).is_none() {
                    hist_len -= 1;
                    hist_ring[pick] = hist_ring[hist_len];
                }
            }
            8 => {
                // Strategy Submit or Cancel
                if strat_len < 16 {
                    let side = if (r & 0x200) == 0 {
                        Side::Bid
                    } else {
                        Side::Ask
                    };
                    let price_ticks = if side == Side::Bid {
                        mid_ticks - 1 - ((r >> 16) % 3) as i64
                    } else {
                        mid_ticks + 1 + ((r >> 16) % 3) as i64
                    };
                    let sid = StrategyOrderId(next_strat_id);
                    next_strat_id += 1;
                    let outcome = sim
                        .submit_limit_order(
                            &book,
                            sid,
                            side,
                            Price::from_raw(price_ticks * TICK),
                            Qty::from_whole(25).unwrap(),
                            TimeInForce::Gtc,
                            ts,
                            &mut fills,
                        )
                        .unwrap();
                    if outcome.leaves_qty.raw() > 0 && strat_len < strat_ring.len() {
                        strat_ring[strat_len] = sid;
                        strat_len += 1;
                    }
                } else {
                    let pick = (r as usize) % strat_len;
                    let sid = strat_ring[pick];
                    let _ = sim.cancel_strategy_order(sid);
                    strat_len -= 1;
                    strat_ring[pick] = strat_ring[strat_len];
                }
            }
            _ => {
                // Historical Non-Cross 'P' Trade
                let p = Price::from_raw((mid_ticks + ((r % 5) as i64 - 2)) * TICK);
                sim.on_historical_trade(None, p, Qty::from_whole(30).unwrap(), ts, &mut fills);
            }
        }
        if (step + 1) % 50_000 == 0 {
            sim.verify_invariants();
            book.verify_invariants();
        }
    }

    sim.verify_invariants();
    book.verify_invariants();

    let after = snapshot_stats();
    assert_eq!(
        after.allocs, before.allocs,
        "heap alloc during 200k matching_sim stress"
    );
    assert_eq!(
        after.deallocs, before.deallocs,
        "heap dealloc during 200k matching_sim stress"
    );
    assert_eq!(after.violations, 0);
    drop(_running);
}
