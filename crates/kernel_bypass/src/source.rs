use crate::sys::rdtscp;
use crate::{BypassError, BypassStats};
use core::hint::spin_loop;
use core_types::TimestampNs;
use mem_infra::SpscProducer;
use packet_ingest::{
    parse_eth_ipv4_udp, BigEndianFeedHeader, CaptureCursor, FeedHeaderParser, MmapCapture,
    PacketDescriptor, SequenceTracker, FLAG_VLAN_TAGGED, LINKTYPE_ETHERNET,
};

/// Zero-copy L2 Ethernet frame reference yielded inside `PacketSource::poll_burst`.
#[derive(Copy, Clone, Debug)]
pub struct RawFrame<'a> {
    pub capture_ts: TimestampNs,
    pub rx_tsc: u64,
    /// Byte offset from start of `MmapCapture` (`0` for live NIC DMA rings).
    pub frame_offset: u64,
    pub link_type: u32,
    pub rx_queue: u16,
    pub frame: &'a [u8],
}

/// Static zero-overhead packet source interface (monomorphized; zero `dyn` vtable dispatch).
pub trait PacketSource {
    /// Polls up to `max_burst` zero-copy frames and invokes `on_frame` for each packet.
    /// Returns the number of raw frames delivered in this burst.
    fn poll_burst<F>(&mut self, max_burst: usize, on_frame: F) -> Result<usize, BypassError>
    where
        F: FnMut(&RawFrame<'_>);

    /// Returns `true` when an offline capture reaches EOF (live NIC sources return `false`).
    fn is_exhausted(&self) -> bool;
}

/// Zero-copy offline PCAP / PCAPNG source backed by `packet_ingest::MmapCapture`.
pub struct MmapPcapSource<'a> {
    cursor: CaptureCursor<'a>,
    eof: bool,
}

impl<'a> MmapPcapSource<'a> {
    pub fn from_mmap(capture: &'a MmapCapture) -> Result<Self, BypassError> {
        let cursor = CaptureCursor::new(capture.as_bytes())?;
        Ok(Self { cursor, eof: false })
    }

    pub fn from_bytes(bytes: &'a [u8]) -> Result<Self, BypassError> {
        let cursor = CaptureCursor::new(bytes)?;
        Ok(Self { cursor, eof: false })
    }
}

impl PacketSource for MmapPcapSource<'_> {
    #[inline]
    fn poll_burst<F>(&mut self, max_burst: usize, mut on_frame: F) -> Result<usize, BypassError>
    where
        F: FnMut(&RawFrame<'_>),
    {
        if self.eof || max_burst == 0 {
            return Ok(0);
        }

        let mut count = 0usize;
        while count < max_burst {
            match self.cursor.next_packet()? {
                Some(raw) => {
                    let frame = RawFrame {
                        capture_ts: raw.capture_ts,
                        rx_tsc: rdtscp(),
                        frame_offset: raw.frame_offset as u64,
                        link_type: raw.link_type,
                        rx_queue: 0,
                        frame: raw.frame,
                    };
                    on_frame(&frame);
                    count += 1;
                }
                None => {
                    self.eof = true;
                    break;
                }
            }
        }
        Ok(count)
    }

    #[inline]
    fn is_exhausted(&self) -> bool {
        self.eof
    }
}
/// Static enum dispatch across compiled packet backends (zero `dyn`, zero heap boxing).
pub enum StaticPacketSource<'a> {
    MmapPcap(MmapPcapSource<'a>),
    #[cfg(feature = "dpdk")]
    Dpdk(crate::dpdk::DpdkPollSource),
    #[cfg(feature = "ef_vi")]
    EfVi(crate::efvi::EfViPollSource),
}

impl PacketSource for StaticPacketSource<'_> {
    #[inline]
    fn poll_burst<F>(&mut self, max_burst: usize, on_frame: F) -> Result<usize, BypassError>
    where
        F: FnMut(&RawFrame<'_>),
    {
        match self {
            Self::MmapPcap(s) => s.poll_burst(max_burst, on_frame),
            #[cfg(feature = "dpdk")]
            Self::Dpdk(s) => s.poll_burst(max_burst, on_frame),
            #[cfg(feature = "ef_vi")]
            Self::EfVi(s) => s.poll_burst(max_burst, on_frame),
        }
    }

    #[inline]
    fn is_exhausted(&self) -> bool {
        match self {
            Self::MmapPcap(s) => s.is_exhausted(),
            #[cfg(feature = "dpdk")]
            Self::Dpdk(s) => s.is_exhausted(),
            #[cfg(feature = "ef_vi")]
            Self::EfVi(s) => s.is_exhausted(),
        }
    }
}

/// Zero-allocation ingestion runner bridging any static `PacketSource` directly into
/// `mem_infra::SpscProducer<PacketDescriptor, N>` with batch-amortized `Ordering::Release` commits.
pub struct BypassIngestRunner<S, P = BigEndianFeedHeader> {
    source: S,
    parser: P,
    seq_tracker: SequenceTracker,
    stats: BypassStats,
}

impl<S: PacketSource> BypassIngestRunner<S, BigEndianFeedHeader> {
    #[must_use]
    pub const fn new(source: S) -> Self {
        Self::with_parser(source, BigEndianFeedHeader)
    }
}

impl<S: PacketSource, P: FeedHeaderParser> BypassIngestRunner<S, P> {
    #[must_use]
    pub const fn with_parser(source: S, parser: P) -> Self {
        Self {
            source,
            parser,
            seq_tracker: SequenceTracker::new(),
            stats: BypassStats::ZERO,
        }
    }

    #[inline]
    #[must_use]
    pub const fn stats(&self) -> BypassStats {
        self.stats
    }

    #[inline]
    #[must_use]
    pub fn source(&self) -> &S {
        &self.source
    }

    /// Executes one busy-poll burst of up to `BATCH` frames (`<= 64`), dissects Ethernet II / IPv4 / UDP
    /// zero-copy, tracks sequence gaps, and publishes `PacketDescriptor`s to `producer`.
    #[inline]
    pub fn poll_and_publish<const N: usize, const BATCH: usize>(
        &mut self,
        producer: &mut SpscProducer<'_, PacketDescriptor, N>,
    ) -> Result<usize, BypassError> {
        let mut staging = [PacketDescriptor::default(); BATCH];
        let mut staged = 0usize;
        let parser = &self.parser;
        let seq_tracker = &mut self.seq_tracker;
        let stats = &mut self.stats;

        let raw_rx = self.source.poll_burst(BATCH, |raw| {
            stats.raw_frames_polled += 1;

            if raw.link_type != LINKTYPE_ETHERNET {
                stats.skipped_non_udp += 1;
                return;
            }
            let Some(udp) = parse_eth_ipv4_udp(raw.frame) else {
                stats.skipped_non_udp += 1;
                return;
            };
            let Some(feed) = parser.parse(udp.payload) else {
                stats.skipped_malformed_feed += 1;
                return;
            };

            let seq_check = seq_tracker.observe(feed.seq_num);
            let vlan_flag = (udp.vlan_tagged as u16) * FLAG_VLAN_TAGGED;

            staging[staged] = PacketDescriptor {
                capture_ts: raw.capture_ts,
                exchange_ts: feed.exchange_ts,
                seq_num: feed.seq_num,
                payload_offset: raw
                    .frame_offset
                    .saturating_add(udp.payload_offset_in_frame as u64),
                payload_len: udp.payload.len() as u32,
                gap_count: seq_check.gap_count,
                src_ip: udp.src_ip,
                dst_ip: udp.dst_ip,
                src_port: udp.src_port,
                dst_port: udp.dst_port,
                flags: seq_check.flags | vlan_flag,
                seq_gap_flag: seq_check.seq_gap_flag,
                _pad: [0u8; 9],
            };
            staged += 1;
        })?;

        if raw_rx == 0 {
            stats.empty_polls += 1;
            return Ok(0);
        }

        let mut pushed = 0usize;
        while pushed < staged {
            let n = producer.try_push_batch(&staging[pushed..staged]);
            if n == 0 {
                spin_loop();
            } else {
                pushed += n;
            }
        }

        self.stats.descriptors_published += staged as u64;
        self.stats.seq_gap_events = self.seq_tracker.total_gaps();
        self.stats.seq_dropped_packets = self.seq_tracker.total_dropped();
        Ok(staged)
    }

    /// Drains an offline source until EOF (or runs until `max_empty_polls` on live NICs).
    pub fn run_until_exhausted<const N: usize>(
        &mut self,
        producer: &mut SpscProducer<'_, PacketDescriptor, N>,
    ) -> Result<BypassStats, BypassError> {
        while !self.source.is_exhausted() {
            let _ = self.poll_and_publish::<N, 64>(producer)?;
        }
        Ok(self.stats)
    }
}
