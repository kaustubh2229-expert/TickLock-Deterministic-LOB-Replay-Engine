use crate::accounting::PositionLedger;
use crate::histogram::{StageHistograms, StageSummaries};
use crate::pcap_gen::UDP_FEED_PREFIX_LEN;
use crate::sha256::Sha256;
use crate::strategy::{BookSnapshotView, ExecutionStrategy, StrategyAction, StrategyActionKind};
use core::mem::size_of;
use core_types::{Price, Qty, SymbolId, TimestampNs};
use kernel_bypass::{
    rdtscp, BypassIngestRunner, MmapPcapSource, PacketSource, StaticPacketSource, TscCalibrator,
};
use latency_impact::{
    AlmgrenChrissConfig, DualLegLatencyModel, EventScheduler, GatewayEventOutcome, LatencyGateway,
    LatencyProfile,
};
use matching_sim::{
    MatchingSimulator, OrderSubmitOutcome, SimConfig, StrategyFill, SynthOrderStatus,
};
use mem_infra::{
    enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory, HugePageSize, SpscRingBuffer,
};
use order_book::{LimitOrderBook, OrderBookConfig};
use packet_ingest::{MmapCapture, PacketDescriptor};
use protocol_codecs::{decode_itch_message, EventKind, NormalizedEvent, StockLocateTable};
use risk_guard::{OrderIntent, RiskGuard, RiskLimits};
use std::path::Path;

pub const INBOUND_RING_CAP: usize = 1024;
pub const OUTBOUND_RING_CAP: usize = 1024;
const BATCH_SIZE: usize = 64;

/// Configuration for an end-to-end deterministic replay simulation.
#[derive(Copy, Clone, Debug)]
pub struct ReplayConfig {
    pub symbol_id: SymbolId,
    pub max_orders: u32,
    pub max_levels_per_side: u32,
    pub max_strategy_orders: u32,
    pub scheduler_capacity: usize,
    pub seed: u64,
    pub feed_latency_median_ns: u64,
    pub feed_latency_sigma_1e8: i64,
    pub order_latency_median_ns: u64,
    pub order_latency_sigma_1e8: i64,
    pub record_histograms: bool,
    pub enforce_zero_alloc: bool,
    pub pin_core: Option<usize>,
    pub try_huge_pages: bool,
    pub huge_page_size: HugePageSize,
    pub risk_limits: RiskLimits,
    pub kill_switch_on_risk_breach: bool,
}

impl Default for ReplayConfig {
    fn default() -> Self {
        Self {
            symbol_id: SymbolId(1),
            max_orders: 131_072,
            max_levels_per_side: 4_096,
            max_strategy_orders: 1_024,
            scheduler_capacity: 4_096,
            seed: 0xDEAD_BEEF_CAFE_BABE,
            feed_latency_median_ns: 12_000,
            feed_latency_sigma_1e8: 20_000_000,
            order_latency_median_ns: 18_000,
            order_latency_sigma_1e8: 25_000_000,
            record_histograms: true,
            enforce_zero_alloc: true,
            pin_core: None,
            try_huge_pages: true,
            huge_page_size: HugePageSize::TwoMiB,
            risk_limits: RiskLimits::default(),
            kill_switch_on_risk_breach: false,
        }
    }
}

/// Four independent SHA-256 digests proving bit-for-bit replay determinism.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct DeterminismDigests {
    pub book_state_sha256: [u8; 32],
    pub fills_sha256: [u8; 32],
    pub pnl_sha256: [u8; 32],
    pub event_log_sha256: [u8; 32],
}

/// Complete report returned by `run_pcap_replay`.
#[derive(Copy, Clone, Debug)]
pub struct ReplayReport {
    pub packets_ingested: u64,
    pub events_decoded: u64,
    pub strategy_actions_emitted: u64,
    pub gateway_events_processed: u64,
    pub cancel_rejects: u64,
    pub stale_ioc_misses: u64,
    pub final_mark_price: Price,
    pub ledger: PositionLedger,
    pub digests: DeterminismDigests,
    pub histograms: StageSummaries,
    pub elapsed_wall_ns: u64,
    pub heap_allocs_in_running: u64,
    pub heap_deallocs_in_running: u64,
}

#[derive(Debug)]
pub enum RunnerError {
    AbiMismatch,
    Message(String),
}

impl core::fmt::Display for RunnerError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::AbiMismatch => write!(
                f,
                "Rust/C++20 FFI ABI
verification failed"
            ),
            Self::Message(m) => write!(f, "{m}"),
        }
    }
}

impl std::error::Error for RunnerError {}

/// Executes a full end-to-end deterministic PCAP replay against `strategy` using zero heap
/// allocations after `Init`, recording stage-by-stage `rdtscp` histograms and streaming SHA-256 digests.
pub fn run_pcap_replay<S: ExecutionStrategy>(
    pcap_path: &Path,
    cfg: &ReplayConfig,
    strategy: &mut S,
    calibrator: &TscCalibrator,
) -> Result<ReplayReport, RunnerError> {
    if !cpp_kernels::verify_abi() {
        return Err(RunnerError::AbiMismatch);
    }

    if let Some(core_id) = cfg.pin_core {
        let _ = kernel_bypass::pin_current_thread_to_core(core_id);
    }

    // --- Init Phase: pre-allocate all mmap buffers, arenas, slabs, ring buffers, and histograms ---
    let mmap = MmapCapture::open(pcap_path).map_err(|e| {
        RunnerError::Message(format!(
            "mmap open failed:
{e:?}"
        ))
    })?;

    let book_cfg = OrderBookConfig {
        symbol_id: cfg.symbol_id,
        max_orders: cfg.max_orders,
        max_levels_per_side: cfg.max_levels_per_side,
    };
    let mut sim_cfg = SimConfig::default_for_symbol(cfg.symbol_id);
    sim_cfg.max_strategy_orders = cfg.max_strategy_orders;
    sim_cfg.max_historical_orders = cfg.max_orders as usize;

    let ring_in_bytes = size_of::<SpscRingBuffer<PacketDescriptor, INBOUND_RING_CAP>>() + 256;
    let ring_out_bytes = size_of::<SpscRingBuffer<StrategyAction, OUTBOUND_RING_CAP>>() + 256;
    let total_arena_bytes = book_cfg.required_arena_bytes()
        + sim_cfg.required_arena_bytes()
        + EventScheduler::required_bytes(cfg.scheduler_capacity)
        + StageHistograms::required_bytes()
        + ring_in_bytes
        + ring_out_bytes
        + 65_536;

    let mut arena_config = ArenaConfig::new(total_arena_bytes);
    arena_config.try_huge_pages = cfg.try_huge_pages;
    arena_config.huge_page_size = cfg.huge_page_size;
    let arena = ArenaMemory::new(arena_config).map_err(|e| {
        RunnerError::Message(format!(
            "arena init failed:
{e:?}"
        ))
    })?;

    let mut book = LimitOrderBook::new_in(&arena, book_cfg).map_err(|e| {
        RunnerError::Message(format!(
            "book init failed:
{e:?}"
        ))
    })?;
    let mut sim = MatchingSimulator::new_in(&arena, sim_cfg).map_err(|e| {
        RunnerError::Message(format!(
            "matching_sim init
failed: {e:?}"
        ))
    })?;

    let feed_profile = if cfg.feed_latency_sigma_1e8 == 0 {
        LatencyProfile::Constant {
            latency_ns: cfg.feed_latency_median_ns,
        }
    } else {
        LatencyProfile::log_normal(
            cfg.feed_latency_median_ns,
            cfg.feed_latency_sigma_1e8,
            2_000,
            500_000,
        )
    };
    let order_profile = if cfg.order_latency_sigma_1e8 == 0 {
        LatencyProfile::Constant {
            latency_ns: cfg.order_latency_median_ns,
        }
    } else {
        LatencyProfile::log_normal(
            cfg.order_latency_median_ns,
            cfg.order_latency_sigma_1e8,
            4_000,
            500_000,
        )
    };
    let latency_model = DualLegLatencyModel::new(feed_profile, order_profile, cfg.seed, true);
    let mut gateway = LatencyGateway::new_in(
        &arena,
        cfg.symbol_id,
        cfg.scheduler_capacity,
        latency_model,
        AlmgrenChrissConfig::default(),
    )
    .map_err(|e| {
        RunnerError::Message(format!(
            "gateway init failed:
{e:?}"
        ))
    })?;

    let inbound_rb: &mut SpscRingBuffer<PacketDescriptor, INBOUND_RING_CAP> =
        SpscRingBuffer::new_in(&arena).map_err(|e| {
            RunnerError::Message(format!(
                "inbound ring
init failed: {e:?}"
            ))
        })?;
    let (mut in_prod, mut in_cons) = inbound_rb.split();

    let outbound_rb: &mut SpscRingBuffer<StrategyAction, OUTBOUND_RING_CAP> =
        SpscRingBuffer::new_in(&arena).map_err(|e| {
            RunnerError::Message(format!(
                "outbound ring
init failed: {e:?}"
            ))
        })?;
    let (mut out_prod, mut out_cons) = outbound_rb.split();

    let hists = StageHistograms::new_in(&arena).map_err(|e| {
        RunnerError::Message(format!(
            "histogram init
failed: {e:?}"
        ))
    })?;

    let src = StaticPacketSource::MmapPcap(MmapPcapSource::from_mmap(&mmap).map_err(|e| {
        RunnerError::Message(format!(
            "pcap source
init failed: {e:?}"
        ))
    })?);
    let mut ingest_runner = BypassIngestRunner::new(src);

    // Pre-allocate symbol locate table in arena so it does not sit on the thread stack.
    let sym_ptr = arena
        .alloc_zeroed_array::<StockLocateTable<256>, 64>(1)
        .map_err(|e| {
            RunnerError::Message(format!(
                "symbol table alloc
failed: {e:?}"
            ))
        })?;
    // SAFETY: Exclusively owned arena allocation initialized to `StockLocateTable::new()`.
    let symbols = unsafe {
        sym_ptr.as_ptr().write(StockLocateTable::<256>::new());
        &mut *sym_ptr.as_ptr()
    };

    let capture_bytes = mmap.as_bytes();
    let mut pkt_batch = [PacketDescriptor::default(); BATCH_SIZE];
    let mut action_batch = [StrategyAction::default(); BATCH_SIZE];
    let mut passive_fills = [StrategyFill::default(); 32];
    let mut active_fills = [StrategyFill::default(); 32];

    let mut ledger = PositionLedger::new();
    let mut risk = RiskGuard::<OUTBOUND_RING_CAP>::new(cfg.risk_limits);
    let mut kill_switch_sent = false;
    let mut kill_cancel_ids = [0u64; OUTBOUND_RING_CAP];
    let mut fills_hasher = Sha256::new();
    let mut event_log_hasher = Sha256::new();

    let mut packets_ingested = 0u64;
    let mut events_decoded = 0u64;
    let mut strategy_actions_emitted = 0u64;
    let mut gateway_events_processed = 0u64;
    let mut last_ts = TimestampNs::ZERO;

    let record_hists = cfg.record_histograms;

    // --- Enter Running Phase (zero-allocation enforcement active if enabled) ---
    let running_guard = if cfg.enforce_zero_alloc {
        Some(enter_running_scope())
    } else {
        None
    };
    let stats_before = snapshot_stats();
    let wall_t0 = rdtscp();

    loop {
        // Stage 1: Packet Ingest (mmap/bypass -> Ethernet/IPv4/UDP dissect -> inbound SPSC)
        let t_ing0 = if record_hists { rdtscp() } else { 0 };
        let published = ingest_runner
            .poll_and_publish::<INBOUND_RING_CAP, BATCH_SIZE>(&mut in_prod)
            .map_err(|e| {
                RunnerError::Message(format!(
                    "ingest failed:
{e:?}"
                ))
            })?;
        let popped = in_cons.try_pop_batch(&mut pkt_batch);
        if record_hists && popped > 0 {
            let ing_ns = calibrator.cycles_to_ns(rdtscp().wrapping_sub(t_ing0)) / (popped as u64);
            hists.ingest.record(ing_ns);
        }

        if popped == 0 {
            if published == 0 && ingest_runner.source().is_exhausted() {
                break;
            }
            continue;
        }

        packets_ingested += popped as u64;

        for desc in &pkt_batch[..popped] {
            let Some(udp_payload) = desc.payload_slice(capture_bytes) else {
                continue;
            };
            if udp_payload.len() < UDP_FEED_PREFIX_LEN {
                continue;
            }
            let msg_count = u16::from_be_bytes([udp_payload[16], udp_payload[17]]) as usize;
            let mut cursor = UDP_FEED_PREFIX_LEN;

            for _ in 0..msg_count {
                if cursor >= udp_payload.len() {
                    break;
                }

                let t_e2e0 = if record_hists { rdtscp() } else { 0 };

                // Stage 2: Binary Protocol Decode (ITCH 5.0 -> 64B NormalizedEvent)
                let (ev, consumed) = match decode_itch_message(&udp_payload[cursor..], symbols) {
                    Ok(pair) => pair,
                    Err(_) => break,
                };
                cursor += consumed;
                events_decoded += 1;
                last_ts = desc.exchange_ts;

                let t_dec1 = if record_hists { rdtscp() } else { 0 };
                if record_hists {
                    hists
                        .decode
                        .record(calibrator.cycles_to_ns(t_dec1.wrapping_sub(t_e2e0)));
                }

                hash_normalized_event(&ev, &mut event_log_hasher);

                // Stage 3: L3 Book Update + Passive FIFO Queue Advancement
                let passive_count = sim
                    .on_normalized_event(&mut book, &ev, &mut passive_fills)
                    .map_err(|e| RunnerError::Message(format!("book/sim update error: {e:?}")))?;

                if ev.kind == EventKind::OrderExecuted {
                    if let Some(ex) = ev.as_executed() {
                        gateway
                            .impact_mut()
                            .record_market_volume(last_ts, ex.exec_qty);
                    }
                } else if ev.kind == EventKind::Trade {
                    if let Some(tr) = ev.as_trade() {
                        gateway.impact_mut().record_market_volume(last_ts, tr.qty);
                    }
                }

                let t_book1 = if record_hists { rdtscp() } else { 0 };
                if record_hists {
                    hists
                        .book_update
                        .record(calibrator.cycles_to_ns(t_book1.wrapping_sub(t_dec1)));
                }

                // Stage 4: ExecutionStrategy Evaluation (Passive Fills + L1/L2/L3 Book View -> Outbound SPSC)
                let p_n = passive_count.min(passive_fills.len());
                for fill in &passive_fills[..p_n] {
                    risk.record_fill_for_order(
                        fill.strat_order_id.0,
                        fill.side,
                        fill.exec_qty,
                        fill.is_complete != 0,
                    );
                    ledger.on_fill(fill);
                    hash_strategy_fill(fill, &mut fills_hasher);
                    strategy.on_fill(fill, &mut out_prod);
                }

                let mark_px = gateway
                    .synthetic_mid(&book, last_ts)
                    .or_else(|| book.best_bid())
                    .or_else(|| book.best_ask())
                    .unwrap_or(Price::ZERO);

                let view = build_book_snapshot(&book, last_ts, mark_px, &ledger);
                strategy.on_book_update(&view, &ev, &mut out_prod);

                let t_strat1 = if record_hists { rdtscp() } else { 0 };
                if record_hists {
                    hists
                        .strategy_eval
                        .record(calibrator.cycles_to_ns(t_strat1.wrapping_sub(t_book1)));
                }

                // Stage 5: Outbound SPSC -> Dual-Leg LatencyGateway + Impact + Synthetic Matching
                let n_acts = out_cons.try_pop_batch(&mut action_batch);
                strategy_actions_emitted += n_acts as u64;

                for act in &action_batch[..n_acts] {
                    match act.kind {
                        StrategyActionKind::SubmitLimit => {
                            let decision = risk.check_and_register(OrderIntent {
                                timestamp: act.strategy_ts,
                                order_id: act.strat_order_id.0,
                                price: act.price,
                                qty: act.qty,
                                side: act.side,
                                symbol_id: act.symbol_id.0,
                            });
                            if decision.accepted {
                                let _ = gateway.enqueue_limit_order(
                                    act.strategy_ts,
                                    act.strat_order_id,
                                    act.side,
                                    act.price,
                                    act.qty,
                                    act.tif,
                                );
                            } else {
                                strategy.on_order_result(
                                    &OrderSubmitOutcome {
                                        strat_order_id: act.strat_order_id,
                                        status: SynthOrderStatus::Rejected,
                                        filled_qty: Qty::ZERO,
                                        leaves_qty: Qty::ZERO,
                                        fill_count: 0,
                                        initial_qty_ahead: Qty::ZERO,
                                        initial_hidden_ahead: Qty::ZERO,
                                    },
                                    act.strategy_ts,
                                    &mut out_prod,
                                );
                                if cfg.kill_switch_on_risk_breach {
                                    risk.trip_kill_switch();
                                }
                            }
                        }
                        StrategyActionKind::SubmitMarket => {
                            let decision = risk.check_and_register(OrderIntent {
                                timestamp: act.strategy_ts,
                                order_id: act.strat_order_id.0,
                                price: Price::ZERO,
                                qty: act.qty,
                                side: act.side,
                                symbol_id: act.symbol_id.0,
                            });
                            if decision.accepted {
                                let _ = gateway.enqueue_market_order(
                                    act.strategy_ts,
                                    act.strat_order_id,
                                    act.side,
                                    act.qty,
                                );
                            } else {
                                strategy.on_order_result(
                                    &OrderSubmitOutcome {
                                        strat_order_id: act.strat_order_id,
                                        status: SynthOrderStatus::Rejected,
                                        filled_qty: Qty::ZERO,
                                        leaves_qty: Qty::ZERO,
                                        fill_count: 0,
                                        initial_qty_ahead: Qty::ZERO,
                                        initial_hidden_ahead: Qty::ZERO,
                                    },
                                    act.strategy_ts,
                                    &mut out_prod,
                                );
                                if cfg.kill_switch_on_risk_breach {
                                    risk.trip_kill_switch();
                                }
                            }
                        }
                        StrategyActionKind::Cancel => {
                            risk.cancel_order(act.strat_order_id.0);
                            let _ = gateway.enqueue_cancel(act.strategy_ts, act.strat_order_id);
                        }
                        StrategyActionKind::Modify => {
                            let _ = gateway.enqueue_modify(
                                act.strategy_ts,
                                act.strat_order_id,
                                act.price,
                                act.qty,
                            );
                        }
                        StrategyActionKind::NoOp => {}
                    }
                }

                if risk.is_killed() && !kill_switch_sent {
                    let count = risk.resting_order_ids(&mut kill_cancel_ids);
                    for &order_id in &kill_cancel_ids[..count] {
                        let _ = gateway
                            .enqueue_cancel(last_ts, matching_sim::StrategyOrderId(order_id));
                        risk.cancel_order(order_id);
                    }
                    kill_switch_sent = true;
                }

                let drained = gateway
                    .drain_due(
                        last_ts,
                        &book,
                        &mut sim,
                        &mut active_fills,
                        |outcome, fills| {
                            hash_gateway_outcome(&outcome, &mut event_log_hasher);
                            if let GatewayEventOutcome::OrderProcessed {
                                outcome: submit_outcome,
                                arrival_ts,
                                ..
                            } = outcome
                            {
                                if matches!(
                                    submit_outcome.status,
                                    SynthOrderStatus::Filled | SynthOrderStatus::Canceled
                                ) {
                                    risk.cancel_order(submit_outcome.strat_order_id.0);
                                }
                                strategy.on_order_result(
                                    &submit_outcome,
                                    arrival_ts,
                                    &mut out_prod,
                                );
                            } else if let GatewayEventOutcome::CancelAccepted {
                                strat_order_id,
                                arrival_ts,
                            } = outcome
                            {
                                strategy.on_cancel_accepted(
                                    strat_order_id,
                                    arrival_ts,
                                    &mut out_prod,
                                );
                            }
                            for f in fills {
                                risk.record_fill_for_order(
                                    f.strat_order_id.0,
                                    f.side,
                                    f.exec_qty,
                                    f.is_complete != 0,
                                );
                                ledger.on_fill(f);
                                hash_strategy_fill(f, &mut fills_hasher);
                                strategy.on_fill(f, &mut out_prod);
                            }
                            if let GatewayEventOutcome::CancelRejected {
                                strat_order_id,
                                arrival_ts,
                            } = outcome
                            {
                                strategy.on_cancel_reject(
                                    strat_order_id,
                                    arrival_ts,
                                    &mut out_prod,
                                );
                            }
                        },
                    )
                    .map_err(|e| {
                        RunnerError::Message(format!(
                            "gateway
drain error: {e:?}"
                        ))
                    })?;
                gateway_events_processed += drained as u64;

                if record_hists {
                    let t_end = rdtscp();
                    hists
                        .match_sim
                        .record(calibrator.cycles_to_ns(t_end.wrapping_sub(t_strat1)));
                    hists
                        .end_to_end
                        .record(calibrator.cycles_to_ns(t_end.wrapping_sub(t_e2e0)));
                }
            }
        }
    }

    // Drain any remaining in-flight gateway commands past the last packet timestamp.
    let final_horizon = TimestampNs(u64::MAX);
    let tail_drained = gateway
        .drain_due(
            final_horizon,
            &book,
            &mut sim,
            &mut active_fills,
            |outcome, fills| {
                hash_gateway_outcome(&outcome, &mut event_log_hasher);
                if let GatewayEventOutcome::OrderProcessed {
                    outcome: submit_outcome,
                    arrival_ts,
                    ..
                } = outcome
                {
                    strategy.on_order_result(&submit_outcome, arrival_ts, &mut out_prod);
                } else if let GatewayEventOutcome::CancelAccepted {
                    strat_order_id,
                    arrival_ts,
                } = outcome
                {
                    strategy.on_cancel_accepted(strat_order_id, arrival_ts, &mut out_prod);
                }
                for f in fills {
                    risk.record_fill(f.side, f.exec_qty);
                    ledger.on_fill(f);
                    hash_strategy_fill(f, &mut fills_hasher);
                    strategy.on_fill(f, &mut out_prod);
                }
                if let GatewayEventOutcome::CancelRejected {
                    strat_order_id,
                    arrival_ts,
                } = outcome
                {
                    strategy.on_cancel_reject(strat_order_id, arrival_ts, &mut out_prod);
                }
            },
        )
        .map_err(|e| {
            RunnerError::Message(format!(
                "tail gateway drain
error: {e:?}"
            ))
        })?;
    gateway_events_processed += tail_drained as u64;

    let elapsed_wall_ns = calibrator.cycles_to_ns(rdtscp().wrapping_sub(wall_t0));

    // Finalize deterministic SHA-256 digests while still inside zero-alloc Running scope.
    let final_mark_price = gateway
        .synthetic_mid(&book, last_ts)
        .or_else(|| book.best_bid())
        .or_else(|| book.best_ask())
        .unwrap_or(Price::ZERO);

    let book_state_sha256 = hash_final_book_state(&book);
    let mut pnl_hasher = Sha256::new();
    ledger.hash_into(final_mark_price, &mut pnl_hasher);
    let pnl_sha256 = pnl_hasher.finalize();
    let fills_sha256 = fills_hasher.finalize();
    let event_log_sha256 = event_log_hasher.finalize();

    let stats_after = snapshot_stats();
    drop(running_guard);

    let heap_allocs = stats_after.allocs.saturating_sub(stats_before.allocs);
    let heap_deallocs = stats_after.deallocs.saturating_sub(stats_before.deallocs);

    Ok(ReplayReport {
        packets_ingested,
        events_decoded,
        strategy_actions_emitted,
        gateway_events_processed,
        cancel_rejects: gateway.cancel_reject_count(),
        stale_ioc_misses: gateway.stale_ioc_miss_count(),
        final_mark_price,
        ledger,
        digests: DeterminismDigests {
            book_state_sha256,
            fills_sha256,
            pnl_sha256,
            event_log_sha256,
        },
        histograms: hists.summaries(),
        elapsed_wall_ns,
        heap_allocs_in_running: heap_allocs,
        heap_deallocs_in_running: heap_deallocs,
    })
}

/// Runs the full PCAP replay twice with freshly constructed strategies and asserts bit-for-bit
/// SHA-256 identity across book state, order fills, PnL, and event logs.
pub fn verify_bit_exact_determinism<S, F>(
    pcap_path: &Path,
    cfg: &ReplayConfig,
    mut make_strategy: F,
    calibrator: &TscCalibrator,
) -> Result<(ReplayReport, ReplayReport), RunnerError>
where
    S: ExecutionStrategy,
    F: FnMut() -> S,
{
    let mut strat_a = make_strategy();
    let run_a = run_pcap_replay(pcap_path, cfg, &mut strat_a, calibrator)?;

    let mut strat_b = make_strategy();
    let run_b = run_pcap_replay(pcap_path, cfg, &mut strat_b, calibrator)?;

    if run_a.digests != run_b.digests {
        return Err(RunnerError::Message(format!(
            "DETERMINISM VIOLATION:\n run_a={:?}\n run_b={:?}",
            run_a.digests, run_b.digests
        )));
    }
    if run_a.events_decoded != run_b.events_decoded || run_a.ledger != run_b.ledger {
        return Err(RunnerError::Message(
            "DETERMINISM VIOLATION: event count or ledger state
diverged"
                .to_owned(),
        ));
    }

    Ok((run_a, run_b))
}

#[inline]
fn build_book_snapshot(
    book: &LimitOrderBook<'_>,
    ts: TimestampNs,
    synthetic_mid: Price,
    ledger: &PositionLedger,
) -> BookSnapshotView {
    let bid_lvl = book.best_bid_level();
    let ask_lvl = book.best_ask_level();
    let bids = book.bid_levels();
    let asks = book.ask_levels();

    BookSnapshotView {
        ts,
        best_bid: bid_lvl.map_or(Price::ZERO, |l| l.price),
        best_bid_qty: bid_lvl.map_or(Qty::ZERO, |l| l.total_qty),
        best_ask: ask_lvl.map_or(Price::ZERO, |l| l.price),
        best_ask_qty: ask_lvl.map_or(Qty::ZERO, |l| l.total_qty),
        synthetic_mid,
        net_position: ledger.net_position,
        total_net_pnl_1e8: ledger.total_net_pnl(synthetic_mid).raw(),
        bid_levels_ptr: bids.as_ptr(),
        ask_levels_ptr: asks.as_ptr(),
        bid_depth: bids.len() as u32,
        ask_depth: asks.len() as u32,
        symbol_id: book.symbol_id(),
        has_bid: bid_lvl.is_some() as u8,
        has_ask: ask_lvl.is_some() as u8,
        _pad: [0u8; 34],
    }
}

fn hash_final_book_state(book: &LimitOrderBook<'_>) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update_u32(book.symbol_id().0);
    h.update_u32(book.active_order_count());
    h.update_u32(book.active_level_count());
    h.update_i64(book.best_bid().map_or(i64::MIN, |p| p.raw()));
    h.update_i64(book.best_ask().map_or(i64::MAX, |p| p.raw()));

    for lvl in book.bid_levels() {
        h.update_u8(lvl.side);
        h.update_i64(lvl.price.raw());
        h.update_i64(lvl.total_qty.raw());
        h.update_u32(lvl.order_count);
    }
    for lvl in book.ask_levels() {
        h.update_u8(lvl.side);
        h.update_i64(lvl.price.raw());
        h.update_i64(lvl.total_qty.raw());
        h.update_u32(lvl.order_count);
    }
    h.finalize()
}

#[inline]
fn hash_strategy_fill(fill: &StrategyFill, h: &mut Sha256) {
    h.update_u64(fill.strat_order_id.0);
    h.update_u64(fill.ts.as_nanos());
    h.update_i64(fill.exec_price.raw());
    h.update_i64(fill.exec_qty.raw());
    h.update_i64(fill.leaves_qty.raw());
    h.update_i64(fill.fee_1e8);
    h.update_u8(fill.side as u8);
    h.update_u8(fill.liquidity as u8);
    h.update_u8(fill.is_complete);
}

#[inline]
fn hash_normalized_event(ev: &NormalizedEvent, h: &mut Sha256) {
    h.update_u64(ev.timestamp.as_nanos());
    h.update_u32(ev.symbol_id.0);
    h.update_u8(ev.kind as u8);
    if let Some(a) = ev.as_add() {
        h.update_u64(a.order_id.0);
        h.update_i64(a.price.raw());
        h.update_i64(a.qty.raw());
        h.update_u8(a.side as u8);
    } else if let Some(c) = ev.as_cancel() {
        h.update_u64(c.order_id.0);
        h.update_i64(c.canceled_qty.raw());
        h.update_u8(c.is_full_delete);
    } else if let Some(e) = ev.as_executed() {
        h.update_u64(e.order_id.0);
        h.update_i64(e.exec_qty.raw());
        h.update_u64(e.match_number);
    } else if let Some(r) = ev.as_replace() {
        h.update_u64(r.orig_order_id.0);
        h.update_u64(r.new_order_id.0);
        h.update_i64(r.new_price.raw());
        h.update_i64(r.new_qty.raw());
    } else if let Some(t) = ev.as_trade() {
        h.update_i64(t.price.raw());
        h.update_i64(t.qty.raw());
        h.update_u64(t.match_number);
    }
}

#[inline]
fn hash_gateway_outcome(outcome: &GatewayEventOutcome, h: &mut Sha256) {
    match *outcome {
        GatewayEventOutcome::FeedDelivered {
            delivery_ts,
            feed_seq,
            ..
        } => {
            h.update_u8(1);
            h.update_u64(delivery_ts.as_nanos());
            h.update_u64(feed_seq);
        }
        GatewayEventOutcome::OrderProcessed {
            outcome,
            arrival_ts,
            impact,
        } => {
            h.update_u8(2);
            h.update_u64(arrival_ts.as_nanos());
            h.update_u64(outcome.strat_order_id.0);
            h.update_u8(outcome.status as u8);
            h.update_i64(outcome.filled_qty.raw());
            h.update_i64(impact.total_shift_1e8);
        }
        GatewayEventOutcome::CancelAccepted {
            strat_order_id,
            arrival_ts,
        } => {
            h.update_u8(3);
            h.update_u64(strat_order_id.0);
            h.update_u64(arrival_ts.as_nanos());
        }
        GatewayEventOutcome::CancelRejected {
            strat_order_id,
            arrival_ts,
        } => {
            h.update_u8(4);
            h.update_u64(strat_order_id.0);
            h.update_u64(arrival_ts.as_nanos());
        }
        GatewayEventOutcome::ExecReportDelivered {
            strat_order_id,
            delivery_ts,
        } => {
            h.update_u8(5);
            h.update_u64(strat_order_id.0);
            h.update_u64(delivery_ts.as_nanos());
        }
    }
}
