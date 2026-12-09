use core::ffi::c_void;
use core_types::{Price, Qty, Side, SymbolId, SCALE_FACTOR};
use kernel_bypass::TscCalibrator;
use matching_sim::{StrategyFill, StrategyOrderId, TimeInForce};
use protocol_codecs::NormalizedEvent;
use sim_runner::{
    generate_synthetic_itch_pcap, run_pcap_replay, verify_bit_exact_determinism, BookSnapshotView,
    CActionEmitter, CStrategyAdapter, CStrategyCallbacks, HdrHistogramFixed, MarketMakerConfig,
    MarketMakerQueueJumper, ReplayConfig, StrategyAction,
};
use std::fs;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};

mem_infra::install_alloc_guard!();

static TEST_LOCK: Mutex<()> = Mutex::new(());

fn test_lock() -> MutexGuard<'static, ()> {
    TEST_LOCK.lock().expect("sim_runner test lock poisoned")
}

fn temp_pcap(tag: &str) -> PathBuf {
    let mut p = std::env::temp_dir();
    p.push(format!(
        "sim_runner_test_{}_{}.pcap",
        std::process::id(),
        tag
    ));
    p
}

#[test]
fn hdr_histogram_exact_low_buckets_and_percentiles() {
    let _test_lock = test_lock();
    let arena = mem_infra::ArenaMemory::new(mem_infra::ArenaConfig::new(64 * 1024)).expect("arena");
    let ptr = arena
        .alloc_zeroed_array::<HdrHistogramFixed, 64>(1)
        .expect("hist");
    // SAFETY: Exclusively owned arena allocation.
    let h = unsafe { &mut *ptr.as_ptr() };
    h.reset();

    for v in 1u64..=1_000 {
        h.record(v);
    }
    assert_eq!(h.count(), 1_000);
    let s = h.summary();
    assert_eq!(s.min_ns, 1);
    assert_eq!(s.max_ns, 1_000);
    assert_eq!(s.mean_ns, 500);
    // HDR 6-bit sub-bucket accuracy is <= 1.56%.
    assert!((s.p50_ns as i64 - 500).abs() <= 16);
    assert!((s.p99_ns as i64 - 990).abs() <= 20);
    assert!((s.p99_9_ns as i64 - 999).abs() <= 20);
}

/// Simulated C++20/23 external strategy state interacting strictly via `extern "C"` callbacks.
#[repr(C)]
struct ExternalCppState {
    symbol_id: u32,
    next_id: u64,
    updates_seen: u64,
    fills_seen: u64,
    orders_emitted: u64,
}

unsafe extern "C" fn cpp_on_book_update(
    user_data: *mut c_void,
    view: *const BookSnapshotView,
    _l3_event: *const NormalizedEvent,
    emitter: *const CActionEmitter,
) {
    // SAFETY: Guaranteed valid for synchronous callback invocation by `CStrategyAdapter`.
    unsafe {
        let st = &mut *user_data.cast::<ExternalCppState>();
        let v = &*view;
        let em = &*emitter;
        st.updates_seen += 1;

        // Every 500th book update, post a passive bid at best_bid directly into Rust's SPSC ring.
        if v.has_bid != 0 && v.has_ask != 0 && (st.updates_seen % 500) == 0 {
            let oid = StrategyOrderId(st.next_id);
            st.next_id += 1;
            let act = StrategyAction::submit_limit(
                v.ts,
                SymbolId(st.symbol_id),
                oid,
                Side::Bid,
                v.best_bid,
                Qty::from_raw(10 * SCALE_FACTOR),
                TimeInForce::PostOnly,
            );
            if em.emit(&act) {
                st.orders_emitted += 1;
            }
        }
    }
}

unsafe extern "C" fn cpp_on_fill(
    user_data: *mut c_void,
    _fill: *const StrategyFill,
    _emitter: *const CActionEmitter,
) {
    // SAFETY: Valid for callback duration.
    unsafe {
        let st = &mut *user_data.cast::<ExternalCppState>();
        st.fills_seen += 1;
    }
}

#[test]
fn c_abi_extern_c_strategy_bridge_zero_heap() {
    let _test_lock = test_lock();
    let path = temp_pcap("c_abi_bridge");
    generate_synthetic_itch_pcap(&path, 50_000, SymbolId(1), 0x1122_3344_5566_7788)
        .expect("generate pcap");

    let calibrator = TscCalibrator::from_hz(3_000_000_000, 0, 0).expect("calibrator");
    let cfg = ReplayConfig {
        symbol_id: SymbolId(1),
        seed: 0xABCD_EF01_2345_6789,
        enforce_zero_alloc: true,
        ..ReplayConfig::default()
    };

    let mut cpp_state = ExternalCppState {
        symbol_id: 1,
        next_id: 1,
        updates_seen: 0,
        fills_seen: 0,
        orders_emitted: 0,
    };

    let cbs = CStrategyCallbacks {
        user_data: (&mut cpp_state as *mut ExternalCppState).cast::<c_void>(),
        on_book_update: Some(cpp_on_book_update),
        on_fill: Some(cpp_on_fill),
        on_cancel_reject: None,
    };

    // SAFETY: `cpp_state` outlives `adapter` and callbacks never retain borrowed pointers.
    let mut adapter = unsafe { CStrategyAdapter::new(cbs) };
    let report = run_pcap_replay(&path, &cfg, &mut adapter, &calibrator).expect("c_abi replay");

    assert_eq!(report.events_decoded, 50_000);
    assert_eq!(report.heap_allocs_in_running, 0);
    assert_eq!(report.heap_deallocs_in_running, 0);
    assert_eq!(cpp_state.updates_seen, 50_000);
    assert!(cpp_state.orders_emitted > 0);
    assert_eq!(report.strategy_actions_emitted, cpp_state.orders_emitted);

    let _ = fs::remove_file(&path);
}

#[test]
fn determinism_200k_events_bit_exact_sha256_zero_heap() {
    let _test_lock = test_lock();
    let path = temp_pcap("det_200k");
    generate_synthetic_itch_pcap(&path, 200_000, SymbolId(1), 0x9988_7766_5544_3322)
        .expect("generate 200k pcap");

    let calibrator = TscCalibrator::calibrate(10).expect("calibrator");
    let cfg = ReplayConfig {
        symbol_id: SymbolId(1),
        seed: 0xFACE_B00C_DEAD_BEEF,
        enforce_zero_alloc: true,
        record_histograms: true,
        ..ReplayConfig::default()
    };

    let (run_a, run_b) = verify_bit_exact_determinism(
        &path,
        &cfg,
        || MarketMakerQueueJumper::new(MarketMakerConfig::default()),
        &calibrator,
    )
    .expect("200k determinism check failed");

    assert_eq!(run_a.events_decoded, 200_000);
    assert_eq!(run_a.digests, run_b.digests);
    assert_eq!(run_a.heap_allocs_in_running, 0);
    assert_eq!(run_a.heap_deallocs_in_running, 0);
    assert_eq!(run_b.heap_allocs_in_running, 0);
    assert_eq!(run_b.heap_deallocs_in_running, 0);
    assert!(run_a.final_mark_price > Price::ZERO);
    assert_eq!(run_a.histograms.decode.count, 200_000);

    let _ = fs::remove_file(&path);
}

/// Full 10-million-event bit-for-bit SHA-256 determinism verification.
/// Run via: `cargo test -p sim_runner --release --test determinism_and_strategy --exact determinism_10m_events_bit_exact_sha256_zero_heap`
#[test]
fn determinism_10m_events_bit_exact_sha256_zero_heap() {
    let _test_lock = test_lock();
    const TEN_MILLION: u64 = 10_000_000;
    let path = temp_pcap("det_10m");
    let written =
        generate_synthetic_itch_pcap(&path, TEN_MILLION, SymbolId(1), 0x1357_9BDF_2468_ACE0)
            .expect("generate 10M pcap");
    assert_eq!(written, TEN_MILLION);

    let calibrator = TscCalibrator::calibrate(20).expect("calibrator");
    let cfg = ReplayConfig {
        symbol_id: SymbolId(1),
        seed: 0xDEAD_BEEF_CAFE_BABE,
        enforce_zero_alloc: true,
        record_histograms: true,
        ..ReplayConfig::default()
    };

    let (run_a, run_b) = verify_bit_exact_determinism(
        &path,
        &cfg,
        || MarketMakerQueueJumper::new(MarketMakerConfig::default()),
        &calibrator,
    )
    .expect("10M-event determinism verification failed");

    assert_eq!(run_a.events_decoded, TEN_MILLION);
    assert_eq!(run_b.events_decoded, TEN_MILLION);
    assert_eq!(
        run_a.digests.book_state_sha256,
        run_b.digests.book_state_sha256
    );
    assert_eq!(run_a.digests.fills_sha256, run_b.digests.fills_sha256);
    assert_eq!(run_a.digests.pnl_sha256, run_b.digests.pnl_sha256);
    assert_eq!(
        run_a.digests.event_log_sha256,
        run_b.digests.event_log_sha256
    );
    assert_eq!(run_a.heap_allocs_in_running, 0);
    assert_eq!(run_a.heap_deallocs_in_running, 0);
    assert_eq!(run_b.heap_allocs_in_running, 0);
    assert_eq!(run_b.heap_deallocs_in_running, 0);

    let _ = fs::remove_file(&path);
}
