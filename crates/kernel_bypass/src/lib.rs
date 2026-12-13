#![deny(unsafe_op_in_unsafe_fn, clippy::float_arithmetic, clippy::float_cmp)]

#[cfg(feature = "dpdk")]
pub mod dpdk;
#[cfg(feature = "ef_vi")]
pub mod efvi;
#[cfg(feature = "dpdk")]
pub mod ffi_dpdk;
#[cfg(feature = "ef_vi")]
pub mod ffi_efvi;
pub mod session;
pub mod source;
pub mod sys;

#[cfg(feature = "dpdk")]
pub use dpdk::{init_dpdk_eal, DpdkConfig, DpdkPollSource, DpdkRing, DPDK_MAX_BURST};
#[cfg(feature = "ef_vi")]
pub use efvi::{EfViConfig, EfViPollSource, EFVI_MAX_BURST};
pub use session::{SessionAction, SessionConfig, SessionMachine, SessionState};
pub use source::{BypassIngestRunner, MmapPcapSource, PacketSource, RawFrame, StaticPacketSource};
pub use sys::{
    core_numa_node, cpulist_contains, current_cpu_id, nic_numa_node, pin_current_thread_to_core,
    rdtscp, rdtscp_raw, rdtscp_with_core_numa, verify_numa_locality, TscCalibrator,
};

use packet_ingest::IngestError;

/// Deterministic error surface across offline PCAP, DPDK, `ef_vi`, and Linux pinning APIs.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum BypassError {
    Ingest(IngestError),
    InvalidConfig(&'static str),
    UnsupportedPlatform,
    AffinityFailed(i32),
    CalibrationFailed,
    NumaMismatch {
        core_id: usize,
        core_numa: u32,
        device_numa: u32,
    },
    DpdkError {
        op: &'static str,
        code: i32,
    },
    EfViError {
        op: &'static str,
        code: i32,
    },
}
impl From<IngestError> for BypassError {
    #[inline]
    fn from(e: IngestError) -> Self {
        Self::Ingest(e)
    }
}

/// Zero-allocation telemetry counters for `BypassIngestRunner`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct BypassStats {
    pub raw_frames_polled: u64,
    pub descriptors_published: u64,
    pub skipped_non_udp: u64,
    pub skipped_malformed_feed: u64,
    pub empty_polls: u64,
    pub seq_gap_events: u64,
    pub seq_dropped_packets: u64,
}

impl BypassStats {
    pub const ZERO: Self = Self {
        raw_frames_polled: 0,
        descriptors_published: 0,
        skipped_non_udp: 0,
        skipped_malformed_feed: 0,
        empty_polls: 0,
        seq_gap_events: 0,
        seq_dropped_packets: 0,
    };
}
