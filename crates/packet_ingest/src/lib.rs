#![deny(unsafe_op_in_unsafe_fn)]
#![allow(clippy::large_enum_variant, clippy::unnecessary_map_or)]

pub mod capture;
pub mod mmap;
pub mod time_sync;
pub mod wire;

pub use capture::{CaptureCursor, CaptureFormat, RawPacketRef, LINKTYPE_ETHERNET};
pub use mmap::MmapCapture;
pub use time_sync::{
    ClockAligner, FeedRecovery, MergeHeap, MergeKey, RecoveryState, RetransmissionRequest,
};
pub use wire::{
    parse_eth_ipv4_udp, read_be_u16, read_be_u32, read_be_u64, swap_u16_branchless,
    swap_u32_branchless, swap_u64_branchless, ParsedUdpFrame,
};

use core::hint::spin_loop;
use core::mem::{align_of, size_of};
use core_types::{SequenceNum, TimestampNs};
use mem_infra::SpscProducer;

/// Descriptor flag bitmasks.
pub const FLAG_SEQ_GAP: u16 = 1 << 0;
pub const FLAG_DUPLICATE: u16 = 1 << 1;
pub const FLAG_OUT_OF_ORDER: u16 = 1 << 2;
pub const FLAG_VLAN_TAGGED: u16 = 1 << 3;

/// Default stack staging batch size for amortized SPSC ring buffer publishing.
pub const DEFAULT_INGEST_BATCH: usize = 64;

/// Deterministic ingestion error surface.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum IngestError {
    IoError(i32),
    MmapFailed(i32),
    EmptyFile,
    FileTooLarge,
    InvalidMagic([u8; 4]),
    TruncatedHeader,
    TruncatedPacket,
    MalformedBlock,
    TooManyInterfaces,
    UnknownInterface(u32),
    UnsupportedTimestampResolution(u8),
}

/// Cache-line-aligned framed packet descriptor published across `SpscRingBuffer`.
/// References the raw payload inside `MmapCapture` by `(payload_offset, payload_len)` with zero copies.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct PacketDescriptor {
    pub capture_ts: TimestampNs,  // offset 0..8
    pub exchange_ts: TimestampNs, // offset 8..16
    pub seq_num: SequenceNum,     // offset 16..24
    pub payload_offset: u64,      // offset 24..32 (byte offset in mmap file to UDP payload)
    pub payload_len: u32,         // offset 32..36 (UDP payload length in bytes)
    pub gap_count: u32,           // offset 36..40 (dropped sequence count; 0 if contiguous)
    pub src_ip: u32,              // offset 40..44 (host-order IPv4)
    pub dst_ip: u32,              // offset 44..48 (host-order IPv4)
    pub src_port: u16,            // offset 48..50 (host-order UDP port)
    pub dst_port: u16,            // offset 50..52 (host-order UDP port)
    pub flags: u16,               // offset 52..54 (FLAG_* bitmask)
    pub seq_gap_flag: u8,         // offset 54..55 (1 if dropped sequence gap detected, else 0)
    pub _pad: [u8; 9],            // offset 55..64
}

impl PacketDescriptor {
    #[inline]
    #[must_use]
    pub const fn has_seq_gap(&self) -> bool {
        self.seq_gap_flag != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_duplicate(&self) -> bool {
        (self.flags & FLAG_DUPLICATE) != 0
    }

    #[inline]
    #[must_use]
    pub const fn is_out_of_order(&self) -> bool {
        (self.flags & FLAG_OUT_OF_ORDER) != 0
    }

    /// Zero-copy lookup of the UDP payload slice inside the backing `mmap` bytes.
    #[inline]
    #[must_use]
    pub fn payload_slice<'a>(&self, capture_bytes: &'a [u8]) -> Option<&'a [u8]> {
        let start = usize::try_from(self.payload_offset).ok()?;
        let end = start.checked_add(self.payload_len as usize)?;
        capture_bytes.get(start..end)
    }
}

const _: () = {
    assert!(size_of::<PacketDescriptor>() == 64);
    assert!(align_of::<PacketDescriptor>() == 64);
};

/// Exchange-level metadata extracted zero-copy from the front of a UDP payload.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FeedHeaderInfo {
    pub seq_num: SequenceNum,
    pub exchange_ts: TimestampNs,
}

/// Zero-cost trait for parsing venue-specific UDP framing headers (MoldUDP64, NSE TBT, MDP 3.0, etc.).
pub trait FeedHeaderParser {
    fn parse(&self, udp_payload: &[u8]) -> Option<FeedHeaderInfo>;
}

/// Default 16-byte big-endian exchange framing header:
/// - Bytes `0..8`: `seq_num: u64` (big-endian)
/// - Bytes `8..16`: `exchange_ts_ns: u64` (big-endian)
#[derive(Copy, Clone, Debug, Default)]
pub struct BigEndianFeedHeader;

impl BigEndianFeedHeader {
    pub const HEADER_LEN: usize = 16;
}

impl FeedHeaderParser for BigEndianFeedHeader {
    #[inline(always)]
    fn parse(&self, udp_payload: &[u8]) -> Option<FeedHeaderInfo> {
        if udp_payload.len() < Self::HEADER_LEN {
            return None;
        }
        let seq = read_be_u64(udp_payload, 0)?;
        let exch_ts = read_be_u64(udp_payload, 8)?;
        Some(FeedHeaderInfo {
            seq_num: SequenceNum(seq),
            exchange_ts: TimestampNs(exch_ts),
        })
    }
}

/// Branchless sequence-gap, duplicate, and out-of-order tracker.
#[derive(Copy, Clone, Debug, Default)]
pub struct SequenceTracker {
    expected_seq: u64,
    initialized: bool,
    total_gaps: u64,
    total_dropped: u64,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SequenceCheck {
    pub seq_gap_flag: u8,
    pub gap_count: u32,
    pub flags: u16,
}

impl SequenceTracker {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            expected_seq: 0,
            initialized: false,
            total_gaps: 0,
            total_dropped: 0,
        }
    }

    #[inline]
    #[must_use]
    pub const fn total_gaps(&self) -> u64 {
        self.total_gaps
    }

    #[inline]
    #[must_use]
    pub const fn total_dropped(&self) -> u64 {
        self.total_dropped
    }

    /// Evaluates `seq` against the monotonic sequence cursor without data-dependent branches.
    #[inline(always)]
    pub fn observe(&mut self, seq: SequenceNum) -> SequenceCheck {
        let s = seq.0;
        let init_mask = (self.initialized as u64).wrapping_neg();
        // On first packet (`initialized == false`), treat `eff_expected == s` so zero gap is recorded.
        let eff_expected = (self.expected_seq & init_mask) | (s & !init_mask);

        let is_gap = (s > eff_expected) as u8;
        let is_dup = (self.initialized && s.wrapping_add(1) == eff_expected) as u8;
        let is_ooo =
            (self.initialized && s < eff_expected && s.wrapping_add(1) != eff_expected) as u8;

        let gap_mask = (is_gap as u64).wrapping_neg();
        let raw_dropped = s.wrapping_sub(eff_expected) & gap_mask;
        let gap_count = if raw_dropped > u32::MAX as u64 {
            u32::MAX
        } else {
            raw_dropped as u32
        };

        // Advance `expected_seq` only when `s >= eff_expected` (first packet, contiguous, or forward gap).
        let advance_mask = ((s >= eff_expected) as u64).wrapping_neg();
        self.expected_seq = (s.wrapping_add(1) & advance_mask) | (eff_expected & !advance_mask);
        self.initialized = true;

        self.total_gaps = self.total_gaps.wrapping_add(is_gap as u64);
        self.total_dropped = self.total_dropped.saturating_add(raw_dropped);

        let flags = ((is_gap as u16) * FLAG_SEQ_GAP)
            | ((is_dup as u16) * FLAG_DUPLICATE)
            | ((is_ooo as u16) * FLAG_OUT_OF_ORDER);

        SequenceCheck {
            seq_gap_flag: is_gap,
            gap_count,
            flags,
        }
    }
}

/// Summary telemetry emitted by `PacketIngestEngine`.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct IngestStats {
    pub raw_packets_read: u64,
    pub descriptors_emitted: u64,
    pub skipped_non_udp: u64,
    pub skipped_malformed_feed: u64,
    pub seq_gap_events: u64,
    pub seq_dropped_packets: u64,
}

/// Zero-allocation offline PCAP/PCAPNG packet ingestion engine feeding `SpscRingBuffer`.
pub struct PacketIngestEngine<'a, P = BigEndianFeedHeader> {
    cursor: CaptureCursor<'a>,
    parser: P,
    seq_tracker: SequenceTracker,
    clock_aligner: ClockAligner,
    recovery: FeedRecovery,
    stats: IngestStats,
}

impl<'a> PacketIngestEngine<'a, BigEndianFeedHeader> {
    pub fn from_mmap(capture: &'a MmapCapture) -> Result<Self, IngestError> {
        Self::with_parser(capture.as_bytes(), BigEndianFeedHeader)
    }

    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, IngestError> {
        Self::with_parser(bytes, BigEndianFeedHeader)
    }
}

impl<'a, P: FeedHeaderParser> PacketIngestEngine<'a, P> {
    pub fn with_parser(bytes: &'a [u8], parser: P) -> Result<Self, IngestError> {
        let cursor = CaptureCursor::new(bytes)?;
        Ok(Self {
            cursor,
            parser,
            seq_tracker: SequenceTracker::new(),
            clock_aligner: ClockAligner::new(),
            recovery: FeedRecovery::new(),
            stats: IngestStats::default(),
        })
    }

    #[inline]
    #[must_use]
    pub const fn format(&self) -> CaptureFormat {
        self.cursor.format()
    }

    #[inline]
    #[must_use]
    pub const fn stats(&self) -> IngestStats {
        self.stats
    }

    #[inline]
    #[must_use]
    pub const fn recovery(&self) -> FeedRecovery {
        self.recovery
    }

    #[inline]
    #[must_use]
    pub const fn retransmission_request(&self) -> Option<RetransmissionRequest> {
        self.recovery.last_request()
    }

    /// Transition a detected gap into a modeled retransmission request.
    pub fn request_retransmission(&mut self) -> Option<RetransmissionRequest> {
        self.recovery.request_retransmission()
    }

    /// Calibrate NIC capture timestamps against exchange-engine timestamps.
    pub fn observe_clock_pair(&mut self, nic_ts: TimestampNs, exchange_ts: TimestampNs) {
        self.clock_aligner.observe_pair(nic_ts, exchange_ts);
    }

    /// Reads the next descriptor and returns its capture timestamp normalized to the calibrated
    /// exchange clock. The ordinary `next_descriptor` method remains raw-capture compatible.
    pub fn next_aligned_descriptor(&mut self) -> Result<Option<PacketDescriptor>, IngestError> {
        let Some(mut descriptor) = self.next_descriptor()? else {
            return Ok(None);
        };
        descriptor.capture_ts = self.clock_aligner.normalize(descriptor.capture_ts);
        Ok(Some(descriptor))
    }

    /// Reads and dissects the next valid UDP market-data packet into a `PacketDescriptor`.
    /// Skips non-Ethernet / non-IPv4 / non-UDP packets without allocating.
    #[inline]
    pub fn next_descriptor(&mut self) -> Result<Option<PacketDescriptor>, IngestError> {
        while let Some(raw) = self.cursor.next_packet()? {
            self.stats.raw_packets_read += 1;

            if raw.link_type != LINKTYPE_ETHERNET {
                self.stats.skipped_non_udp += 1;
                continue;
            }

            let Some(udp) = parse_eth_ipv4_udp(raw.frame) else {
                self.stats.skipped_non_udp += 1;
                continue;
            };

            let Some(feed_hdr) = self.parser.parse(udp.payload) else {
                self.stats.skipped_malformed_feed += 1;
                continue;
            };

            let seq_check = self.seq_tracker.observe(feed_hdr.seq_num);
            self.recovery.observe(feed_hdr.seq_num);
            let vlan_flag = (udp.vlan_tagged as u16) * FLAG_VLAN_TAGGED;
            let payload_offset = raw
                .frame_offset
                .checked_add(udp.payload_offset_in_frame)
                .ok_or(IngestError::TruncatedPacket)? as u64;

            self.stats.descriptors_emitted += 1;
            self.stats.seq_gap_events = self.seq_tracker.total_gaps();
            self.stats.seq_dropped_packets = self.seq_tracker.total_dropped();

            return Ok(Some(PacketDescriptor {
                capture_ts: raw.capture_ts,
                exchange_ts: feed_hdr.exchange_ts,
                seq_num: feed_hdr.seq_num,
                payload_offset,
                payload_len: udp.payload.len() as u32,
                gap_count: seq_check.gap_count,
                src_ip: udp.src_ip,
                dst_ip: udp.dst_ip,
                src_port: udp.src_port,
                dst_port: udp.dst_port,
                flags: seq_check.flags | vlan_flag,
                seq_gap_flag: seq_check.seq_gap_flag,
                _pad: [0u8; 9],
            }));
        }

        Ok(None)
    }

    /// Streams the entire capture into `producer` using stack-staged batches (`DEFAULT_INGEST_BATCH`)
    /// to amortize cross-core `Ordering::Release` cache-line commits. Zero heap allocations.
    pub fn ingest_all_into<const N: usize>(
        &mut self,
        producer: &mut SpscProducer<'_, PacketDescriptor, N>,
    ) -> Result<IngestStats, IngestError> {
        let mut staging = [PacketDescriptor::default(); DEFAULT_INGEST_BATCH];

        loop {
            let mut count = 0usize;
            while count < DEFAULT_INGEST_BATCH {
                match self.next_descriptor()? {
                    Some(desc) => {
                        staging[count] = desc;
                        count += 1;
                    }
                    None => break,
                }
            }

            if count == 0 {
                break;
            }

            let mut pushed = 0usize;
            while pushed < count {
                let n = producer.try_push_batch(&staging[pushed..count]);
                if n == 0 {
                    spin_loop();
                } else {
                    pushed += n;
                }
            }
        }

        Ok(self.stats)
    }

    /// Streaming variant of [`Self::ingest_all_into`] that publishes calibrated monotonic
    /// capture timestamps after `observe_clock_pair` has established the clock offset.
    pub fn ingest_all_aligned_into<const N: usize>(
        &mut self,
        producer: &mut SpscProducer<'_, PacketDescriptor, N>,
    ) -> Result<IngestStats, IngestError> {
        let mut staging = [PacketDescriptor::default(); DEFAULT_INGEST_BATCH];

        loop {
            let mut count = 0usize;
            while count < DEFAULT_INGEST_BATCH {
                match self.next_aligned_descriptor()? {
                    Some(desc) => {
                        staging[count] = desc;
                        count += 1;
                    }
                    None => break,
                }
            }
            if count == 0 {
                break;
            }

            let mut pushed = 0usize;
            while pushed < count {
                let n = producer.try_push_batch(&staging[pushed..count]);
                if n == 0 {
                    spin_loop();
                } else {
                    pushed += n;
                }
            }
        }
        Ok(self.stats)
    }
}
