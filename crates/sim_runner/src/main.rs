use core_types::{Qty, SymbolId};
use kernel_bypass::TscCalibrator;
use sim_runner::{
    digest_to_hex_bytes, generate_synthetic_itch_pcap, run_pcap_replay,
    verify_bit_exact_determinism, LatencySummary, MarketMakerConfig, MarketMakerQueueJumper,
    ObimConfig, ObimExitPolicy, OrderBookImbalanceMomentum, PositionLedger, ReplayConfig,
    ReplayReport,
};
use std::env;
use std::fs;
use std::path::PathBuf;

mem_infra::install_alloc_guard!();

fn hex_str(digest: &[u8; 32]) -> String {
    let bytes = digest_to_hex_bytes(digest);
    core::str::from_utf8(&bytes).unwrap_or("").to_owned()
}

fn print_stage_row(name: &str, s: &LatencySummary) {
    println!(
        " {:<14} | {:>10} | {:>6} | {:>6} | {:>6} | {:>6} | {:>7} |
{:>7} | {:>8}",
        name, s.count, s.min_ns, s.mean_ns, s.p50_ns, s.p90_ns, s.p99_ns, s.p99_9_ns, s.max_ns
    );
}

fn print_report(title: &str, r: &ReplayReport) {
    let eps = if r.elapsed_wall_ns > 0 {
        ((r.events_decoded as u128) * 1_000_000_000u128) / (r.elapsed_wall_ns as u128)
    } else {
        0
    };

    println!("\n=== {title} ===");
    println!(
        "Events decoded : {} ({} packets) | Throughput: {}
events/sec",
        r.events_decoded, r.packets_ingested, eps
    );
    println!(
        "Strategy       : actions={} | gw_events={} |
cancel_rejects={} | stale_misses={}",
        r.strategy_actions_emitted,
        r.gateway_events_processed,
        r.cancel_rejects,
        r.stale_ioc_misses
    );
    println!(
        "Accounting     : fills={} (maker={}, taker={}) | pos={} |
net_pnl={} | fees={}",
        r.ledger.total_fills,
        r.ledger.maker_fills,
        r.ledger.taker_fills,
        PositionLedger::format_1e8(r.ledger.net_position.raw()),
        PositionLedger::format_1e8(r.ledger.total_net_pnl(r.final_mark_price).raw()),
        PositionLedger::format_1e8(r.ledger.cumulative_fees_1e8),
    );
    println!(
        "Heap (Running) : allocs={} | deallocs={}",
        r.heap_allocs_in_running, r.heap_deallocs_in_running
    );
    println!("SHA-256 Digests:");
    println!(
        " book_state     : {}",
        hex_str(&r.digests.book_state_sha256)
    );
    println!(" fills          : {}", hex_str(&r.digests.fills_sha256));
    println!(" pnl            : {}", hex_str(&r.digests.pnl_sha256));
    println!(" event_log      : {}", hex_str(&r.digests.event_log_sha256));
    println!("Stage Latency Histograms (ns):");
    println!(
        " {:<14} | {:>10} | {:>6} | {:>6} | {:>6} | {:>6} | {:>7} |
{:>7} | {:>8}",
        "stage", "samples", "min", "mean", "p50", "p90", "p99", "p99.9", "max"
    );
    println!(" {}", "-".repeat(88));
    print_stage_row("ingest", &r.histograms.ingest);
    print_stage_row("decode", &r.histograms.decode);
    print_stage_row("book_update", &r.histograms.book_update);
    print_stage_row("strategy_eval", &r.histograms.strategy_eval);
    print_stage_row("match_sim", &r.histograms.match_sim);
    print_stage_row("end_to_end", &r.histograms.end_to_end);
}

fn run_selected_strategy<S, F>(
    target_pcap: &std::path::Path,
    cfg: &ReplayConfig,
    calibrator: &TscCalibrator,
    verify_det: bool,
    bench_mode: bool,
    mut make_strategy: F,
) where
    S: sim_runner::ExecutionStrategy,
    F: FnMut() -> S,
{
    if verify_det {
        let (run_a, run_b) =
            verify_bit_exact_determinism(target_pcap, cfg, &mut make_strategy, calibrator)
                .expect("bit-for-bit determinism verification failed");
        print_report("Determinism Verification Run A", &run_a);
        print_report("Determinism Verification Run B", &run_b);
        println!("\nPASS: Run A and Run B matched bit-for-bit across all 4 SHA-256 digests.");
    } else if bench_mode {
        let mut strategy = make_strategy();
        let report = run_pcap_replay(target_pcap, cfg, &mut strategy, calibrator)
            .expect("rdtscp microbenchmark failed");
        print_report("RDTSCP Microbenchmark", &report);
    } else {
        let mut strategy = make_strategy();
        let report =
            run_pcap_replay(target_pcap, cfg, &mut strategy, calibrator).expect("replay failed");
        print_report("LOB Simulation Replay", &report);
    }
}

fn main() {
    let args: Vec<String> = env::args().collect();
    if args.get(1).map(String::as_str) == Some("diff") {
        let mut left = None;
        let mut right = None;
        let mut i = 2;
        while i + 1 < args.len() {
            match args[i].as_str() {
                "--run-a" => left = Some(PathBuf::from(&args[i + 1])),
                "--run-b" => right = Some(PathBuf::from(&args[i + 1])),
                _ => {}
            }
            i += 2;
        }
        let (Some(left), Some(right)) = (left, right) else {
            eprintln!("usage: ticklock diff --run-a <file> --run-b <file>");
            std::process::exit(2);
        };
        match sim_runner::diff_runs(&left, &right) {
            Ok(Some(d)) => println!("diverged at record={} timestamp_ns={} sequence={} left_hash={:016x} right_hash={:016x}", d.record_index, d.timestamp_ns, d.sequence_number, d.left_hash, d.right_hash),
            Ok(None) => println!("runs are bit-exact"),
            Err(error) => { eprintln!("diff failed: {error}"); std::process::exit(1); }
        }
        return;
    }
    let mut pcap_path: Option<PathBuf> = None;
    let mut verify_det = false;
    let mut bench_mode = false;
    let mut events: u64 = 1_000_000;
    let mut seed: u64 = 0xDEAD_BEEF_CAFE_BABE;
    let mut pin_core: Option<usize> = None;
    let mut strategy_name = String::from("market_maker");
    let mut obim_cfg = ObimConfig::default();
    let mut feed_latency_ns: Option<u64> = None;
    let mut order_latency_ns: Option<u64> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--pcap" if i + 1 < args.len() => {
                pcap_path = Some(PathBuf::from(&args[i + 1]));
                i += 2;
            }
            "--verify-determinism" => {
                verify_det = true;
                if events == 1_000_000 {
                    events = 10_000_000;
                }
                i += 1;
            }
            "--bench" => {
                bench_mode = true;
                i += 1;
            }
            "--events" if i + 1 < args.len() => {
                events = args[i + 1].parse().expect(
                    "invalid --events
value",
                );
                i += 2;
            }
            "--seed" if i + 1 < args.len() => {
                seed = args[i + 1].parse().expect(
                    "invalid --seed
value",
                );
                i += 2;
            }
            "--pin-core" if i + 1 < args.len() => {
                pin_core = Some(args[i + 1].parse().expect(
                    "invalid
--pin-core value",
                ));
                i += 2;
            }
            "--feed-latency-ns" if i + 1 < args.len() => {
                feed_latency_ns = Some(
                    args[i + 1]
                        .parse()
                        .expect("invalid --feed-latency-ns value"),
                );
                i += 2;
            }
            "--order-latency-ns" if i + 1 < args.len() => {
                order_latency_ns = Some(
                    args[i + 1]
                        .parse()
                        .expect("invalid --order-latency-ns value"),
                );
                i += 2;
            }
            "--strategy" if i + 1 < args.len() => {
                strategy_name = args[i + 1].clone();
                i += 2;
            }
            "--obim-depth" if i + 1 < args.len() => {
                obim_cfg.depth_levels = args[i + 1].parse().expect("invalid --obim-depth value");
                i += 2;
            }
            "--obim-entry-bps" if i + 1 < args.len() => {
                obim_cfg.entry_threshold_bps =
                    args[i + 1].parse().expect("invalid --obim-entry-bps value");
                i += 2;
            }
            "--obim-exit-bps" if i + 1 < args.len() => {
                obim_cfg.exit_threshold_bps =
                    args[i + 1].parse().expect("invalid --obim-exit-bps value");
                i += 2;
            }
            "--obim-max-position" if i + 1 < args.len() => {
                let units: i64 = args[i + 1]
                    .parse()
                    .expect("invalid --obim-max-position value");
                obim_cfg.max_abs_position =
                    Qty::from_whole(units).expect("--obim-max-position overflow");
                i += 2;
            }
            "--obim-order-qty" if i + 1 < args.len() => {
                let units: i64 = args[i + 1].parse().expect("invalid --obim-order-qty value");
                obim_cfg.order_qty = Qty::from_whole(units).expect("--obim-order-qty overflow");
                i += 2;
            }
            "--obim-max-spread-ticks" if i + 1 < args.len() => {
                obim_cfg.max_entry_spread_ticks = args[i + 1]
                    .parse()
                    .expect("invalid --obim-max-spread-ticks value");
                i += 2;
            }
            "--obim-stop-loss-ticks" if i + 1 < args.len() => {
                obim_cfg.stop_loss_ticks = args[i + 1]
                    .parse()
                    .expect("invalid --obim-stop-loss-ticks value");
                i += 2;
            }
            "--obim-take-profit-ticks" if i + 1 < args.len() => {
                obim_cfg.take_profit_ticks = args[i + 1]
                    .parse()
                    .expect("invalid --obim-take-profit-ticks value");
                i += 2;
            }
            "--obim-cooldown-ns" if i + 1 < args.len() => {
                obim_cfg.cooldown_ns = args[i + 1]
                    .parse()
                    .expect("invalid --obim-cooldown-ns value");
                i += 2;
            }
            "--obim-exit-policy" if i + 1 < args.len() => {
                obim_cfg.exit_policy = match args[i + 1].as_str() {
                    "passive" => ObimExitPolicy::PassiveLimit,
                    "ioc" => ObimExitPolicy::Ioc,
                    _ => panic!("--obim-exit-policy must be passive or ioc"),
                };
                i += 2;
            }
            _ => i += 1,
        }
    }

    let calibrator = TscCalibrator::calibrate(20).expect(
        "TSC
calibration failed",
    );
    let cfg = ReplayConfig {
        symbol_id: SymbolId(1),
        seed,
        pin_core,
        record_histograms: true,
        enforce_zero_alloc: true,
        feed_latency_median_ns: feed_latency_ns
            .unwrap_or(ReplayConfig::default().feed_latency_median_ns),
        feed_latency_sigma_1e8: if feed_latency_ns.is_some() {
            0
        } else {
            ReplayConfig::default().feed_latency_sigma_1e8
        },
        order_latency_median_ns: order_latency_ns
            .unwrap_or(ReplayConfig::default().order_latency_median_ns),
        order_latency_sigma_1e8: if order_latency_ns.is_some() {
            0
        } else {
            ReplayConfig::default().order_latency_sigma_1e8
        },
        ..ReplayConfig::default()
    };

    let (target_pcap, temp_created) = match pcap_path {
        Some(p) => (p, false),
        None => {
            let mut p = env::temp_dir();
            p.push(format!(
                "lob_sim_runner_{}_{}.pcap",
                std::process::id(),
                events
            ));
            println!(
                "Generating synthetic {events}-event ITCH 5.0
PCAP at {} ...",
                p.display()
            );
            generate_synthetic_itch_pcap(&p, events, cfg.symbol_id, seed)
                .expect("failed to generate synthetic PCAP");
            (p, true)
        }
    };

    obim_cfg.symbol_id = cfg.symbol_id;
    match strategy_name.as_str() {
        "market_maker" | "mm" => run_selected_strategy(
            &target_pcap,
            &cfg,
            &calibrator,
            verify_det,
            bench_mode,
            || MarketMakerQueueJumper::new(MarketMakerConfig::default()),
        ),
        "obim" => run_selected_strategy(
            &target_pcap,
            &cfg,
            &calibrator,
            verify_det,
            bench_mode,
            || OrderBookImbalanceMomentum::new(obim_cfg),
        ),
        other => panic!("unknown --strategy '{other}'; use market_maker or obim"),
    }

    if temp_created {
        let _ = fs::remove_file(&target_pcap);
    }
}
