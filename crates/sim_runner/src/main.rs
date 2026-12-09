use core_types::SymbolId;
use kernel_bypass::TscCalibrator;
use sim_runner::{
      digest_to_hex_bytes, generate_synthetic_itch_pcap,
run_pcap_replay,
      verify_bit_exact_determinism, LatencySummary, MarketMakerConfig,
MarketMakerQueueJumper,
      PositionLedger, ReplayConfig, ReplayReport,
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
        name, s.count, s.min_ns, s.mean_ns, s.p50_ns, s.p90_ns,
s.p99_ns, s.p99_9_ns, s.max_ns
    );
}

fn print_report(title: &str, r: &ReplayReport) {
    let eps = if r.elapsed_wall_ns > 0 {
        ((r.events_decoded as u128) * 1_000_000_000u128) /
(r.elapsed_wall_ns as u128)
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
        r.strategy_actions_emitted, r.gateway_events_processed,
r.cancel_rejects, r.stale_ioc_misses
    );
    println!(
        "Accounting     : fills={} (maker={}, taker={}) | pos={} |
net_pnl={} | fees={}",
        r.ledger.total_fills,
        r.ledger.maker_fills,
        r.ledger.taker_fills,
        PositionLedger::format_1e8(r.ledger.net_position.raw()),

PositionLedger::format_1e8(r.ledger.total_net_pnl(r.final_mark_price).
raw()),
         PositionLedger::format_1e8(r.ledger.cumulative_fees_1e8),
    );
    println!(
         "Heap (Running) : allocs={} | deallocs={}",
         r.heap_allocs_in_running, r.heap_deallocs_in_running
    );
    println!("SHA-256 Digests:");
    println!(" book_state     : {}",
hex_str(&r.digests.book_state_sha256));
    println!(" fills          : {}", hex_str(&r.digests.fills_sha256));
    println!(" pnl            : {}", hex_str(&r.digests.pnl_sha256));
    println!(" event_log      : {}",
hex_str(&r.digests.event_log_sha256));
    println!("Stage Latency Histograms (ns):");
    println!(
        " {:<14} | {:>10} | {:>6} | {:>6} | {:>6} | {:>6} | {:>7} |
{:>7} | {:>8}",
        "stage", "samples", "min", "mean", "p50", "p90", "p99",
"p99.9", "max"
    );
    println!(" {}", "-".repeat(88));
    print_stage_row("ingest", &r.histograms.ingest);
    print_stage_row("decode", &r.histograms.decode);
    print_stage_row("book_update", &r.histograms.book_update);
    print_stage_row("strategy_eval", &r.histograms.strategy_eval);
    print_stage_row("match_sim", &r.histograms.match_sim);
    print_stage_row("end_to_end", &r.histograms.end_to_end);
}

fn main() {
    let args: Vec<String> = env::args().collect();
    let mut pcap_path: Option<PathBuf> = None;
    let mut verify_det = false;
    let mut bench_mode = false;
    let mut events: u64 = 1_000_000;
    let mut seed: u64 = 0xDEAD_BEEF_CAFE_BABE;
    let mut pin_core: Option<usize> = None;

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
                 events = args[i + 1].parse().expect("invalid --events
value");
                 i += 2;
             }
            "--seed" if i + 1 < args.len() => {
                seed = args[i + 1].parse().expect("invalid --seed
value");
               i += 2;
            }
            "--pin-core" if i + 1 < args.len() => {
                pin_core = Some(args[i + 1].parse().expect("invalid
--pin-core value"));
                i += 2;
            }
            _ => i += 1,
        }
    }

    let calibrator = TscCalibrator::calibrate(20).expect("TSC
calibration failed");
    let cfg = ReplayConfig {
        symbol_id: SymbolId(1),
        seed,
        pin_core,
        record_histograms: true,
        enforce_zero_alloc: true,
        ..ReplayConfig::default()
    };

    let (target_pcap, temp_created) = match pcap_path {
        Some(p) => (p, false),
        None => {
            let mut p = env::temp_dir();
            p.push(format!("lob_sim_runner_{}_{}.pcap",
std::process::id(), events));
            println!("Generating synthetic {events}-event ITCH 5.0
PCAP at {} ...", p.display());
            generate_synthetic_itch_pcap(&p, events, cfg.symbol_id,
seed)
                .expect("failed to generate synthetic PCAP");
            (p, true)
        }
    };

    let make_mm = ||
MarketMakerQueueJumper::new(MarketMakerConfig::default());

    if verify_det {
        let (run_a, run_b) =
            verify_bit_exact_determinism(&target_pcap, &cfg, make_mm,
&calibrator)
                .expect("bit-for-bit determinism verification
failed");
        print_report("Determinism Verification Run A", &run_a);
        print_report("Determinism Verification Run B", &run_b);
        println!("\nPASS: Run A and Run B matched bit-for-bit across
all 4 SHA-256 digests.");
    } else if bench_mode {
        let mut strat = make_mm();
        let report = run_pcap_replay(&target_pcap, &cfg, &mut strat,
&calibrator)
            .expect("rdtscp microbenchmark failed");
        print_report("RDTSCP Microbenchmark", &report);
    } else {
        let mut strat = make_mm();
        let report =
            run_pcap_replay(&target_pcap, &cfg, &mut strat,
&calibrator).expect("replay failed");
        print_report("LOB Simulation Replay", &report);
    }

    if temp_created {
        let _ = fs::remove_file(&target_pcap);
    }
}
