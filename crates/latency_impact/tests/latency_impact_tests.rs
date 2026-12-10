use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use latency_impact::{
    exp_1e8, isqrt_u128, sqrt_1e8, AlmgrenChrissConfig, AlmgrenChrissModel, DualLegLatencyModel,
    EventScheduler, GatewayEventOutcome, LatencyGateway, LatencyProfile, ScheduledEvent,
    ScheduledKind, TempImpactLaw, TraceReplayMode, Xoroshiro256StarStar,
};
use matching_sim::{
    MatchingSimulator, SimConfig, StrategyFill, StrategyOrderId, SynthOrderStatus, TimeInForce,
};
use mem_infra::{enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory};
use order_book::{LimitOrderBook, OrderBookConfig};
use std::sync::{Mutex, MutexGuard};

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn test_lock() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().expect("latency test lock poisoned")
}

#[test]
fn fixed_point_exp_and_sqrt_accuracy() {
    let _test_lock = test_lock();
    // Exact sqrt identities
    assert_eq!(isqrt_u128(0), 0);
    assert_eq!(isqrt_u128(1), 1);
    assert_eq!(isqrt_u128(10_000_000_000_000_000), 100_000_000);
    assert_eq!(isqrt_u128(u128::MAX), u64::MAX as u128);

    assert_eq!(sqrt_1e8(0), 0);
    assert_eq!(sqrt_1e8(SCALE_FACTOR), SCALE_FACTOR); // sqrt(1.0) == 1.0
    assert_eq!(sqrt_1e8(4 * SCALE_FACTOR), 2 * SCALE_FACTOR); // sqrt(4.0) == 2.0
    assert_eq!(sqrt_1e8(25_000_000), 50_000_000); // sqrt(0.25) == 0.50

    // Fixed-point exp(x) at 10^-8 resolution (within <= 2 ULP of analytical values)
    assert_eq!(exp_1e8(0), 100_000_000);
    assert!((exp_1e8(69_314_718) - 200_000_000).abs() <= 2); // exp(ln 2) = 2.0
    assert!((exp_1e8(-69_314_718) - 50_000_000).abs() <= 2); // exp(-ln 2) = 0.5
    assert!((exp_1e8(100_000_000) - 271_828_183).abs() <= 2); // exp(1.0) = e
    assert!((exp_1e8(-100_000_000) - 36_787_944).abs() <= 2); // exp(-1.0) = 1/e
    assert_eq!(exp_1e8(-2_500_000_000), 0);
}

#[test]
fn scheduler_fifo_tie_breaking_on_equal_timestamps() {
    let _test_lock = test_lock();
    let arena = ArenaMemory::new(ArenaConfig::new(64 * 1024)).expect("arena");
    let mut sched = EventScheduler::new_in(&arena, 64).expect("scheduler");

    let mk = |ts: u64, oid: u64| ScheduledEvent {
        delivery_ts: TimestampNs(ts),
        origin_ts: TimestampNs(ts),
        seq_tiebreak: 0,
        order_id: oid,
        price: Price::ZERO,
        qty: Qty::ZERO,
        aux_u64: 0,
        symbol_id: SymbolId(1),
        kind: ScheduledKind::SubmitLimit,
        side: Side::Bid,
        tif: TimeInForce::Gtc,
        flags: 0,
    };

    sched.schedule(mk(500, 10)).unwrap();
    sched.schedule(mk(200, 20)).unwrap();
    sched.schedule(mk(200, 21)).unwrap();
    sched.schedule(mk(200, 22)).unwrap();
    sched.schedule(mk(100, 30)).unwrap();

    assert_eq!(sched.pop().unwrap().order_id, 30);
    assert_eq!(sched.pop().unwrap().order_id, 20);
    assert_eq!(sched.pop().unwrap().order_id, 21);
    assert_eq!(sched.pop().unwrap().order_id, 22);
    assert_eq!(sched.pop().unwrap().order_id, 10);
    assert!(sched.is_empty());
}

#[test]
fn race_conditions_stale_quote_sniping_and_cancel_reject() {
    let _test_lock = test_lock();
    let sym = SymbolId(1);
    let book_cfg = OrderBookConfig {
        symbol_id: sym,
        max_orders: 256,
        max_levels_per_side: 64,
    };
    let mut sim_cfg = SimConfig::default_for_symbol(sym);
    sim_cfg.max_strategy_orders = 64;
    sim_cfg.max_historical_orders = 256;

    let arena = ArenaMemory::new(ArenaConfig::new(
        book_cfg.required_arena_bytes()
            + sim_cfg.required_arena_bytes()
            + EventScheduler::required_bytes(128)
            + 4096,
    ))
    .expect("arena");

    let mut book = LimitOrderBook::new_in(&arena, book_cfg).expect("book");
    let mut sim = MatchingSimulator::new_in(&arena, sim_cfg).expect("sim");

    // Asymmetric dual-leg latency: 15 us inbound feed, 25 us outbound order gateway.
    let latency = DualLegLatencyModel::new(
        LatencyProfile::constant(15_000),
        LatencyProfile::constant(25_000),
        0x1234_5678_9ABC_DEF0,
        true,
    );
    let mut gw = LatencyGateway::new_in(&arena, sym, 128, latency, AlmgrenChrissConfig::default())
        .expect("gateway");

    let mut fills = [StrategyFill::default(); 8];
    let p100 = Price::from_whole(100).unwrap();
    let p101 = Price::from_whole(101).unwrap();

    // --- Race 1: Stale-Quote Sniping ---
    // At t = 100_000 ns, historical Ask rests at $100 (50 sh).
    sim.on_historical_add(
        &mut book,
        OrderId(1),
        Side::Ask,
        p100,
        Qty::from_whole(50).unwrap(),
        TimestampNs(100_000),
        &mut fills,
    )
    .unwrap();
    // Strategy learns about $100 ask at t = 115_000 ns (after 15 us feed latency).
    let feed_sample = gw.enqueue_feed_event(TimestampNs(100_000), 1).unwrap();
    assert_eq!(feed_sample.delivery_ts, TimestampNs(115_000));

    // At t = 115_000 ns, strategy reacts instantly and fires an IOC Buy @ $100 -> arrives at t = 140_000 ns.
    let ord_sample = gw
        .enqueue_limit_order(
            feed_sample.delivery_ts,
            StrategyOrderId(101),
            Side::Bid,
            p100,
            Qty::from_whole(50).unwrap(),
            TimeInForce::Ioc,
        )
        .unwrap();
    assert_eq!(ord_sample.delivery_ts, TimestampNs(140_000));

    // Meanwhile at t = 130_000 ns (10 us BEFORE strategy order arrives), a faster competitor
    // cancels/sweeps the $100 ask and quotes move to $101!
    sim.on_historical_cancel(&mut book, OrderId(1), None)
        .unwrap();
    sim.on_historical_add(
        &mut book,
        OrderId(2),
        Side::Ask,
        p101,
        Qty::from_whole(50).unwrap(),
        TimestampNs(130_000),
        &mut fills,
    )
    .unwrap();

    let mut saw_stale_miss = false;
    gw.drain_due(
        TimestampNs(145_000),
        &book,
        &mut sim,
        &mut fills,
        |outcome, _| {
            if let GatewayEventOutcome::OrderProcessed { outcome, .. } = outcome {
                assert_eq!(outcome.strat_order_id, StrategyOrderId(101));
                assert_eq!(outcome.status, SynthOrderStatus::Canceled);
                assert_eq!(outcome.filled_qty, Qty::ZERO);
                saw_stale_miss = true;
            }
        },
    )
    .unwrap();
    assert!(saw_stale_miss);
    assert_eq!(gw.stale_ioc_miss_count(), 1);

    // --- Race 2: Cancel-Reject ---
    // Strategy posts a resting Bid @ $100 (100 sh) at t = 200_000 -> rests at t = 225_000.
    sim.on_historical_add(
        &mut book,
        OrderId(3),
        Side::Bid,
        p100,
        Qty::from_whole(100).unwrap(),
        TimestampNs(210_000),
        &mut fills,
    )
    .unwrap();
    gw.enqueue_limit_order(
        TimestampNs(200_000),
        StrategyOrderId(202),
        Side::Bid,
        p100,
        Qty::from_whole(100).unwrap(),
        TimeInForce::Gtc,
    )
    .unwrap();
    gw.drain_due(TimestampNs(230_000), &book, &mut sim, &mut fills, |_, _| {})
        .unwrap();
    assert!(sim.get_strategy_order(StrategyOrderId(202)).is_some());

    // At t = 250_000, strategy sends CancelOrder(202) -> arrives at t = 275_000.
    let cancel_sample = gw
        .enqueue_cancel(TimestampNs(250_000), StrategyOrderId(202))
        .unwrap();
    assert_eq!(cancel_sample.delivery_ts, TimestampNs(275_000));

    // At t = 260_000 (while cancel is in flight!), historical execution sweeps 200 sh at $100,
    // filling both OrderId(3) (100 sh ahead) and our StrategyOrderId(202) (100 sh)!
    let n_fills = sim
        .on_historical_execute(
            &mut book,
            OrderId(3),
            Qty::from_whole(100).unwrap(),
            None,
            TimestampNs(260_000),
            &mut fills,
        )
        .unwrap();
    assert_eq!(n_fills, 0);
    // Second aggressive trade clears our 100 sh at t = 262_000.
    let n_fills2 = sim.on_historical_trade(
        Some(Side::Bid),
        p100,
        Qty::from_whole(100).unwrap(),
        TimestampNs(262_000),
        &mut fills,
    );
    assert_eq!(n_fills2, 1);
    assert_eq!(fills[0].is_complete, 1);
    assert!(sim.get_strategy_order(StrategyOrderId(202)).is_none());

    // At t = 275_000, delayed cancel arrives and must emit CancelRejected.
    let mut saw_cancel_reject = false;
    gw.drain_due(
        TimestampNs(280_000),
        &book,
        &mut sim,
        &mut fills,
        |outcome, _| {
            if let GatewayEventOutcome::CancelRejected {
                strat_order_id,
                arrival_ts,
            } = outcome
            {
                assert_eq!(strat_order_id, StrategyOrderId(202));
                assert_eq!(arrival_ts, TimestampNs(275_000));
                saw_cancel_reject = true;
            }
        },
    )
    .unwrap();
    assert!(saw_cancel_reject);
    assert_eq!(gw.cancel_reject_count(), 1);
}

#[test]
fn almgren_chriss_threshold_permanent_temporary_decay_and_book_depletion() {
    let _test_lock = test_lock();
    let cfg = AlmgrenChrissConfig {
        window_ns: 1_000_000_000,           // 1s
        participation_threshold_bps: 1_000, // 10% threshold
        gamma_1e8: 500_000,                 // 50 bps permanent coefficient
        eta_1e8: 1_000_000,                 // 100 bps temporary coefficient
        temp_decay_tau_ns: 100_000_000,     // 100ms decay constant
        temp_law: TempImpactLaw::SquareRoot,
        depletion_multiplier_bps: 20_000, // 2x excess POV depletion
        max_depletion_bps: 7_500,
    };

    let mut model = AlmgrenChrissModel::new(cfg);
    let mid = Price::from_whole(100).unwrap();

    // 1. Seed 1,000 sh market volume at t = 0.
    model.record_market_volume(TimestampNs(1_000_000), Qty::from_whole(1_000).unwrap());

    // 2. Strategy buys 50 sh -> POV = 50 / 1050 = 4.76% <= 10% threshold -> ZERO impact & ZERO depletion.
    let s1 = model.record_strategy_fill(
        TimestampNs(2_000_000),
        Side::Bid,
        Qty::from_whole(50).unwrap(),
        mid,
    );
    assert_eq!(s1.threshold_exceeded, 0);
    assert_eq!(s1.permanent_shift_1e8, 0);
    assert_eq!(s1.temporary_shift_1e8, 0);
    assert_eq!(s1.book_depletion_bps, 0);
    assert_eq!(model.synthetic_mid_price(mid, TimestampNs(2_000_000)), mid);
    assert_eq!(
        model.effective_level_qty(Qty::from_whole(100).unwrap()),
        Qty::from_whole(100).unwrap()
    );

    // 3. Strategy buys another 200 sh -> total strat = 250, total vol = 1250 -> POV = 20% (10% excess!).
    let s2 = model.record_strategy_fill(
        TimestampNs(3_000_000),
        Side::Bid,
        Qty::from_whole(200).unwrap(),
        mid,
    );
    assert_eq!(s2.threshold_exceeded, 1);
    assert_eq!(s2.participation_bps, 2_000);
    assert!(s2.permanent_shift_1e8 > 0);
    assert!(s2.temporary_shift_1e8 > 0);
    // Excess = 1000 bps * 2.0x = 2000 bps (20%) book depletion -> 100 sh level becomes 80 sh.
    assert_eq!(s2.book_depletion_bps, 2_000);
    assert_eq!(
        model.effective_level_qty(Qty::from_whole(100).unwrap()),
        Qty::from_whole(80).unwrap()
    );
    assert!(model.synthetic_mid_price(mid, TimestampNs(3_000_000)) > mid);

    // 4. Advance by 1 * tau (100ms): temporary impact decays by ~1/e (0.3679), permanent shift persists!
    let s3 = model.snapshot(TimestampNs(103_000_000));
    assert_eq!(s3.permanent_shift_1e8, s2.permanent_shift_1e8);
    let expected_decayed = ((s2.temporary_shift_1e8 as i128) * 36_787_944 / 100_000_000) as i64;
    assert!((s3.temporary_shift_1e8 - expected_decayed).abs() <= 5);

    // 5. Advance by 25 * tau (2.5s): temporary impact decays to 0; permanent shift remains intact.
    let s4 = model.snapshot(TimestampNs(2_503_000_000));
    assert_eq!(s4.temporary_shift_1e8, 0);
    assert_eq!(s4.permanent_shift_1e8, s2.permanent_shift_1e8);
}

#[test]
fn deterministic_seed_reproducibility_100k_events_zero_heap() {
    let _test_lock = test_lock();
    const N_SAMPLES: u64 = 100_000;
    const NIC_TRACE: [u64; 8] = [4_200, 4_550, 4_100, 9_800, 4_300, 4_400, 12_100, 4_250];

    fn run_simulation(seed: u64) -> (u64, u64, i64, [u64; 4]) {
        let arena = ArenaMemory::new(ArenaConfig::new(256 * 1024)).expect("arena");
        let mut sched = EventScheduler::new_in(&arena, 2048).expect("scheduler");

        let mut dual = DualLegLatencyModel::new(
            LatencyProfile::log_normal(12_000, 25_000_000, 5_000, 250_000),
            LatencyProfile::nic_trace(&NIC_TRACE, 8_000, TraceReplayMode::RandomBootstrap),
            seed,
            false,
        );
        let mut impact = AlmgrenChrissModel::new(AlmgrenChrissConfig::default());
        let mut rng = Xoroshiro256StarStar::from_seed(seed ^ 0xA5A5_5A5A_F0F0_0F0F);

        let mut digest: u64 = 0xCBF2_9CE4_8422_2325;
        let mut sum_feed_lat: u64 = 0;

        let _running = enter_running_scope();
        let before = snapshot_stats();

        for i in 0..N_SAMPLES {
            let origin = TimestampNs(1_700_000_000_000 + i * 500);
            let f_sample = dual.sample_feed(origin);
            let o_sample = dual.sample_order(f_sample.delivery_ts);
            sum_feed_lat = sum_feed_lat.wrapping_add(f_sample.latency_ns);

            sched
                .schedule(ScheduledEvent {
                    delivery_ts: o_sample.delivery_ts,
                    origin_ts: o_sample.origin_ts,
                    seq_tiebreak: 0,
                    order_id: i,
                    price: Price::from_whole(100).unwrap(),
                    qty: Qty::from_whole(10).unwrap(),
                    aux_u64: f_sample.latency_ns,
                    symbol_id: SymbolId(1),
                    kind: ScheduledKind::SubmitLimit,
                    side: if (rng.next_u64() & 1) == 0 {
                        Side::Bid
                    } else {
                        Side::Ask
                    },
                    tif: TimeInForce::Gtc,
                    flags: 0,
                })
                .unwrap();

            // Drain due events to keep heap bounded and verify monotonic delivery timestamps.
            while let Some(ev) = sched.pop_due(origin) {
                digest ^= ev.delivery_ts.as_nanos() ^ ev.order_id ^ ev.aux_u64;
                digest = digest.wrapping_mul(0x0000_0100_0000_01B3);
                if (ev.order_id & 7) == 0 {
                    impact.record_market_volume(ev.delivery_ts, Qty::from_whole(100).unwrap());
                } else if (ev.order_id & 31) == 1 {
                    let snap = impact.record_strategy_fill(
                        ev.delivery_ts,
                        ev.side,
                        Qty::from_whole(25).unwrap(),
                        Price::from_whole(100).unwrap(),
                    );
                    digest ^= (snap.total_shift_1e8 as u64) ^ (snap.book_depletion_bps as u64);
                    digest = digest.wrapping_mul(0x0000_0100_0000_01B3);
                }
            }
        }

        // Drain tail events strictly monotonically.
        let mut last_ts = TimestampNs::ZERO;
        while let Some(ev) = sched.pop() {
            assert!(ev.delivery_ts >= last_ts);
            last_ts = ev.delivery_ts;
            digest ^= ev.delivery_ts.as_nanos() ^ ev.seq_tiebreak;
            digest = digest.wrapping_mul(0x0000_0100_0000_01B3);
        }

        let final_shift = impact.total_shift_at(last_ts);

        let after = snapshot_stats();
        assert_eq!(
            after.allocs, before.allocs,
            "heap allocation during Running phase"
        );
        assert_eq!(
            after.deallocs, before.deallocs,
            "heap deallocation during Running phase"
        );
        assert_eq!(after.violations, 0);
        drop(_running);

        (digest, sum_feed_lat, final_shift, dual.prng_state())
    }

    let run_a = run_simulation(0xDEAD_BEEF_CAFE_BABE);
    let run_b = run_simulation(0xDEAD_BEEF_CAFE_BABE);
    let run_c = run_simulation(0xDEAD_BEEF_CAFE_BABF);

    // Exact bit-for-bit reproducibility for identical seeds.
    assert_eq!(run_a, run_b, "identical seeds diverged");
    // Distinct seeds must produce distinct trajectories.
    assert_ne!(run_a.0, run_c.0, "distinct seeds collided");
    assert_ne!(run_a.3, run_c.3);
}
