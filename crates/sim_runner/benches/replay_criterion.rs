use core_types::{OrderId, Price, Qty, Side, SymbolId, TimestampNs, SCALE_FACTOR};
use cpp_kernels::PriceLevel;
use criterion::{black_box, criterion_group, criterion_main, BatchSize, Criterion, Throughput};
use kernel_bypass::TscCalibrator;
use mem_infra::{ArenaConfig, ArenaMemory};
use order_book::{FillRecord, LimitOrderBook, OrderBookConfig};
use protocol_codecs::{
    decode_itch_message, encode_itch_event, AddOrderPayload, NormalizedEvent, ProtocolId,
    StockLocateTable,
};
use sim_runner::{
    generate_synthetic_itch_pcap, run_pcap_replay, top_levels_imbalance_bps, BookSnapshotView,
    MarketMakerConfig, MarketMakerQueueJumper, ObimConfig, OrderBookImbalanceMomentum,
    ReplayConfig,
};
use std::fs;

fn bench_itch_decode_and_book_insert(c: &mut Criterion) {
    let mut group = c.benchmark_group("hot_path_micro");
    group.throughput(Throughput::Elements(1));

    let sample_ev = NormalizedEvent::add_order(
        ProtocolId::Itch50,
        TimestampNs(1_700_000_000_000),
        SymbolId(1),
        0,
        AddOrderPayload {
            order_id: OrderId(42),
            price: Price::from_whole(100).unwrap(),
            qty: Qty::from_raw(50 * SCALE_FACTOR),
            symbol: *b"SIMSYM  ",
            mpid: *b"    ",
            time_in_force: 0,
            side: Side::Bid,
            has_mpid: 0,
            display: b'Y',
            capacity: 0,
            flags: 0,
        },
    );
    let mut wire = [0u8; 64];
    let wire_len = encode_itch_event(&sample_ev, &mut wire).unwrap();
    let mut symbols = StockLocateTable::<256>::new();

    group.bench_function("itch_decode_add_order", |b| {
        b.iter(|| {
            let res = decode_itch_message(black_box(&wire[..wire_len]), &mut symbols).unwrap();
            black_box(res);
        });
    });

    let cfg = OrderBookConfig {
        symbol_id: SymbolId(1),
        max_orders: 16_384,
        max_levels_per_side: 512,
    };
    let arena = ArenaMemory::new(ArenaConfig::new(cfg.required_arena_bytes())).unwrap();
    let mut book = LimitOrderBook::new_in(&arena, cfg).unwrap();
    let mut fills = [FillRecord::default(); 4];
    let mut oid = 1u64;

    group.bench_function("lob_add_and_cancel_cycle", |b| {
        b.iter(|| {
            let id = OrderId(oid);
            oid += 1;
            let px = Price::from_raw(10_000_000_000 + ((oid & 31) as i64) * 1_000_000);
            book.add_limit_order(
                id,
                Side::Bid,
                px,
                Qty::from_raw(25 * SCALE_FACTOR),
                TimestampNs(oid),
                &mut fills,
            )
            .unwrap();
            let res = book.cancel_order(id, None).unwrap();
            black_box(res);
        });
    });

    group.finish();
}

fn bench_end_to_end_pcap_replay(c: &mut Criterion) {
    const BENCH_EVENTS: u64 = 100_000;
    let mut path = std::env::temp_dir();
    path.push(format!("criterion_lob_replay_{}.pcap", std::process::id()));
    generate_synthetic_itch_pcap(&path, BENCH_EVENTS, SymbolId(1), 0x55AA_1234_9876_F00D)
        .expect("generate bench pcap");

    let calibrator = TscCalibrator::calibrate(10).expect("calibrator");
    let cfg = ReplayConfig {
        symbol_id: SymbolId(1),
        record_histograms: true,
        enforce_zero_alloc: false, // Criterion harness manages heap allocations externally
        ..ReplayConfig::default()
    };

    let mut group = c.benchmark_group("end_to_end_replay");
    group.sample_size(10);
    group.throughput(Throughput::Elements(BENCH_EVENTS));

    group.bench_function("pcap_100k_mm_queue_jumper", |b| {
        b.iter_batched(
            || MarketMakerQueueJumper::new(MarketMakerConfig::default()),
            |mut strat| {
                let report = run_pcap_replay(&path, &cfg, &mut strat, &calibrator).unwrap();
                black_box(report.digests);
            },
            BatchSize::SmallInput,
        );
    });

    group.finish();
    let _ = fs::remove_file(&path);
}

fn bench_obim(c: &mut Criterion) {
    let mut bids = [PriceLevel::default(); 5];
    let mut asks = [PriceLevel::default(); 5];
    for (idx, level) in bids.iter_mut().enumerate() {
        level.price = Price::from_raw(100 * SCALE_FACTOR - (idx as i64) * 1_000_000);
        level.total_qty = Qty::from_whole(1 + idx as i64).unwrap();
        level.side = Side::Bid as u8;
    }
    for (idx, level) in asks.iter_mut().enumerate() {
        level.price = Price::from_raw(100 * SCALE_FACTOR + (idx as i64 + 1) * 1_000_000);
        level.total_qty = Qty::from_whole(1 + idx as i64).unwrap();
        level.side = Side::Ask as u8;
    }
    let view = BookSnapshotView {
        ts: TimestampNs(100_000),
        best_bid: bids[0].price,
        best_bid_qty: bids[0].total_qty,
        best_ask: asks[0].price,
        best_ask_qty: asks[0].total_qty,
        synthetic_mid: Price::from_raw(100 * SCALE_FACTOR),
        net_position: Qty::ZERO,
        total_net_pnl_1e8: 0,
        bid_levels_ptr: bids.as_ptr(),
        ask_levels_ptr: asks.as_ptr(),
        bid_depth: 5,
        ask_depth: 5,
        symbol_id: SymbolId(1),
        has_bid: 1,
        has_ask: 1,
        _pad: [0; 34],
    };

    let mut group = c.benchmark_group("obim_hot_path");
    group.throughput(Throughput::Elements(1));
    group.bench_function("top_five_imbalance", |b| {
        b.iter(|| black_box(top_levels_imbalance_bps(black_box(&view), 5)));
    });
    group.finish();

    const BENCH_EVENTS: u64 = 100_000;
    let mut path = std::env::temp_dir();
    path.push(format!("criterion_obim_replay_{}.pcap", std::process::id()));
    generate_synthetic_itch_pcap(&path, BENCH_EVENTS, SymbolId(1), 0x0B1A_1234_5678_9ABC)
        .expect("generate OBIM bench pcap");
    let calibrator = TscCalibrator::calibrate(10).expect("calibrator");
    let cfg = ReplayConfig {
        symbol_id: SymbolId(1),
        record_histograms: true,
        enforce_zero_alloc: false,
        ..ReplayConfig::default()
    };
    let mut group = c.benchmark_group("obim_end_to_end");
    group.sample_size(10);
    group.throughput(Throughput::Elements(BENCH_EVENTS));
    group.bench_function("pcap_100k_obim", |b| {
        b.iter_batched(
            || OrderBookImbalanceMomentum::new(ObimConfig::default()),
            |mut strategy| {
                let report = run_pcap_replay(&path, &cfg, &mut strategy, &calibrator)
                    .expect("OBIM replay failed");
                black_box(report.digests);
            },
            BatchSize::SmallInput,
        );
    });
    group.finish();
    let _ = fs::remove_file(&path);
}

criterion_group!(
    benches,
    bench_itch_decode_and_book_insert,
    bench_end_to_end_pcap_replay,
    bench_obim
);
criterion_main!(benches);
