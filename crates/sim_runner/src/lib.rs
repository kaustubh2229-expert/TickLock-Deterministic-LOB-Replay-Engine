pub mod accounting;
pub mod diff;
pub mod engine;
pub mod execution;
pub mod histogram;
pub mod obim;
pub mod pcap_gen;
pub mod sha256;
pub mod strategy;
pub mod telemetry;

pub use accounting::PositionLedger;
pub use diff::{diff_runs, Divergence, ReplayRecord};
pub use engine::{
    run_pcap_replay, verify_bit_exact_determinism, DeterminismDigests, ReplayConfig, ReplayReport,
    RunnerError, INBOUND_RING_CAP, OUTBOUND_RING_CAP,
};
pub use execution::{
    strategy_action_to_ouch, ExecutionMode, ExecutionSink, LiveNicTxSink, NicTxTransport,
    SimulatedExchangeSink, SinkError,
};
pub use histogram::{HdrHistogramFixed, LatencySummary, StageHistograms, StageSummaries};
pub use obim::{top_levels_imbalance_bps, ObimConfig, ObimExitPolicy, OrderBookImbalanceMomentum};
pub use pcap_gen::{generate_synthetic_itch_pcap, MSGS_PER_UDP_PACKET, UDP_FEED_PREFIX_LEN};
pub use sha256::{digest_to_hex_bytes, Sha256};
pub use strategy::{
    BookSnapshotView, CActionEmitter, CEmitActionFn, CStrategyAdapter, CStrategyCallbacks,
    ExecutionStrategy, MarketMakerConfig, MarketMakerQueueJumper, StrategyAction,
    StrategyActionKind,
};
