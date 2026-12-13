use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core_types::{SequenceNum, TimestampNs};
use mem_infra::{enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory, SpscRingBuffer};
use packet_ingest::{
    BigEndianFeedHeader, CaptureFormat, MmapCapture, PacketDescriptor, PacketIngestEngine,
    FLAG_VLAN_TAGGED, LINKTYPE_ETHERNET,
};
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;

mem_infra::install_alloc_guard!();

/// Synthetic Ethernet II (+ optional 802.1Q VLAN) + IPv4 + UDP frame builder for test generation.
fn build_eth_ipv4_udp_frame(
    src_ip: [u8; 4],
    dst_ip: [u8; 4],
    src_port: u16,
    dst_port: u16,
    vlan_id: Option<u16>,
    udp_payload: &[u8],
) -> Vec<u8> {
    let udp_len = (8 + udp_payload.len()) as u16;
    let ip_total_len = (20 + udp_len as usize) as u16;

    let mut frame = Vec::with_capacity(14 + 4 + ip_total_len as usize);
    // Ethernet II dst/src MAC
    frame.extend_from_slice(&[0x01, 0x00, 0x5E, 0x00, 0x01, 0x01]);
    frame.extend_from_slice(&[0x00, 0x1B, 0x21, 0xAA, 0xBB, 0xCC]);

    if let Some(vid) = vlan_id {
        frame.extend_from_slice(&0x8100u16.to_be_bytes());
        frame.extend_from_slice(&vid.to_be_bytes());
    }
    frame.extend_from_slice(&0x0800u16.to_be_bytes()); // IPv4

    // IPv4 header (20 bytes, IHL=5, proto=UDP(17))
    frame.push(0x45); // Version=4, IHL=5
    frame.push(0x00); // DSCP/ECN
    frame.extend_from_slice(&ip_total_len.to_be_bytes());
    frame.extend_from_slice(&0x1234u16.to_be_bytes()); // ID
    frame.extend_from_slice(&0x4000u16.to_be_bytes()); // DF=1, FragOffset=0
    frame.push(64); // TTL
    frame.push(17); // Protocol = UDP
    frame.extend_from_slice(&0x0000u16.to_be_bytes()); // Checksum (not validated on offline replay)
    frame.extend_from_slice(&src_ip);
    frame.extend_from_slice(&dst_ip);

    // UDP header (8 bytes)
    frame.extend_from_slice(&src_port.to_be_bytes());
    frame.extend_from_slice(&dst_port.to_be_bytes());
    frame.extend_from_slice(&udp_len.to_be_bytes());
    frame.extend_from_slice(&0x0000u16.to_be_bytes()); // Checksum

    // UDP payload
    frame.extend_from_slice(udp_payload);
    frame
}

/// Builds a synthetic non-UDP (ARP) frame to verify deterministic skipping.
fn build_arp_frame() -> Vec<u8> {
    let mut frame = vec![0xFF; 6];
    frame.extend_from_slice(&[0x11, 0x22, 0x33, 0x44, 0x55, 0x66]);
    frame.extend_from_slice(&0x0806u16.to_be_bytes()); // ARP
    frame.extend_from_slice(&[0u8; 28]);
    frame
}

/// Builds a 16-byte BigEndianFeedHeader followed by an 8-byte synthetic order message body.
fn build_feed_payload(seq: u64, exchange_ts_ns: u64, body_tag: u64) -> [u8; 24] {
    let mut out = [0u8; 24];
    out[0..8].copy_from_slice(&seq.to_be_bytes());
    out[8..16].copy_from_slice(&exchange_ts_ns.to_be_bytes());
    out[16..24].copy_from_slice(&body_tag.to_be_bytes());
    out
}

/// Synthetic PCAP writer supporting LE/BE and microsecond/nanosecond timestamps.
struct SyntheticPcap {
    big_endian: bool,
    buf: Vec<u8>,
}

impl SyntheticPcap {
    fn new(big_endian: bool, nanosecond: bool) -> Self {
        let mut s = Self {
            big_endian,
            buf: Vec::with_capacity(4096),
        };
        let magic: u32 = if nanosecond { 0xA1B2_3C4D } else { 0xA1B2_C3D4 };
        s.push_u32(magic);
        s.push_u16(2); // version_major
        s.push_u16(4); // version_minor
        s.push_u32(0); // thiszone
        s.push_u32(0); // sigfigs
        s.push_u32(65535); // snaplen
        s.push_u32(LINKTYPE_ETHERNET);
        s
    }

    fn push_u16(&mut self, v: u16) {
        let bytes = if self.big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        };
        self.buf.extend_from_slice(&bytes);
    }

    fn push_u32(&mut self, v: u32) {
        let bytes = if self.big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        };
        self.buf.extend_from_slice(&bytes);
    }

    fn push_packet(&mut self, ts_sec: u32, ts_subsec: u32, frame: &[u8]) {
        self.push_u32(ts_sec);
        self.push_u32(ts_subsec);
        self.push_u32(frame.len() as u32);
        self.push_u32(frame.len() as u32);
        self.buf.extend_from_slice(frame);
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

/// Synthetic PCAPNG writer supporting LE/BE sections, custom IDB `if_tsresol`/`if_tsoffset`, and EPBs.
struct SyntheticPcapNg {
    big_endian: bool,
    buf: Vec<u8>,
}

impl SyntheticPcapNg {
    fn new(big_endian: bool) -> Self {
        let mut s = Self {
            big_endian,
            buf: Vec::with_capacity(4096),
        };
        s.push_shb();
        s
    }

    fn enc_u16(&self, v: u16) -> [u8; 2] {
        if self.big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    }

    fn enc_u32(&self, v: u32) -> [u8; 4] {
        if self.big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    }

    fn enc_u64(&self, v: u64) -> [u8; 8] {
        if self.big_endian {
            v.to_be_bytes()
        } else {
            v.to_le_bytes()
        }
    }

    fn push_block(&mut self, block_type: u32, body: &[u8]) {
        let pad = (4 - (body.len() & 3)) & 3;
        let total_len = (12 + body.len() + pad) as u32;
        self.buf.extend_from_slice(&self.enc_u32(block_type));
        self.buf.extend_from_slice(&self.enc_u32(total_len));
        self.buf.extend_from_slice(body);
        self.buf.resize(self.buf.len() + pad, 0);
        self.buf.extend_from_slice(&self.enc_u32(total_len));
    }

    fn push_shb(&mut self) {
        let mut body = Vec::with_capacity(16);
        body.extend_from_slice(&self.enc_u32(0x1A2B_3C4D)); // Byte-Order Magic
        body.extend_from_slice(&self.enc_u16(1)); // Major
        body.extend_from_slice(&self.enc_u16(0)); // Minor
        body.extend_from_slice(&self.enc_u64(u64::MAX)); // Unspecified section length (-1)
        self.push_block(0x0A0D_0D0A, &body);
    }

    fn push_idb(&mut self, link_type: u16, tsresol: Option<u8>, tsoffset_secs: Option<i64>) {
        let mut body = Vec::with_capacity(32);
        body.extend_from_slice(&self.enc_u16(link_type));
        body.extend_from_slice(&self.enc_u16(0)); // reserved
        body.extend_from_slice(&self.enc_u32(65535)); // snaplen

        if let Some(res) = tsresol {
            body.extend_from_slice(&self.enc_u16(9)); // if_tsresol
            body.extend_from_slice(&self.enc_u16(1));
            body.extend_from_slice(&[res, 0, 0, 0]);
        }
        if let Some(offset) = tsoffset_secs {
            body.extend_from_slice(&self.enc_u16(14)); // if_tsoffset
            body.extend_from_slice(&self.enc_u16(8));
            body.extend_from_slice(&self.enc_u64(offset as u64));
        }
        if tsresol.is_some() || tsoffset_secs.is_some() {
            body.extend_from_slice(&self.enc_u16(0)); // opt_endofopt
            body.extend_from_slice(&self.enc_u16(0));
        }

        self.push_block(0x0000_0001, &body);
    }

    fn push_epb(&mut self, iface_id: u32, ticks: u64, frame: &[u8]) {
        let pad = (4 - (frame.len() & 3)) & 3;
        let mut body = Vec::with_capacity(20 + frame.len() + pad);
        body.extend_from_slice(&self.enc_u32(iface_id));
        body.extend_from_slice(&self.enc_u32((ticks >> 32) as u32));
        body.extend_from_slice(&self.enc_u32((ticks & 0xFFFF_FFFF) as u32));
        body.extend_from_slice(&self.enc_u32(frame.len() as u32));
        body.extend_from_slice(&self.enc_u32(frame.len() as u32));
        body.extend_from_slice(frame);
        body.resize(body.len() + pad, 0);
        self.push_block(0x0000_0006, &body);
    }

    fn push_dummy_isb(&mut self) {
        // Interface Statistics Block (type 5) should be deterministically skipped.
        let body = [0u8; 12];
        self.push_block(0x0000_0005, &body);
    }

    fn into_bytes(self) -> Vec<u8> {
        self.buf
    }
}

fn write_temp_capture(name: &str, bytes: &[u8]) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("lob_sim_{}_{}", std::process::id(), name));
    fs::write(&path, bytes).expect("write synthetic capture");
    path
}

#[test]
fn pcap_le_us_and_be_ns_mmap_zero_copy_and_sequence_gaps() {
    // --- 1. Little-Endian Microsecond PCAP with VLAN, ARP skip, gap, dup, OOO ---
    let mut pcap_le = SyntheticPcap::new(false, false);

    // Sequence schedule: 1 (ok), 2 (ok), [ARP skip], 5 (gap=2), 5 (dup), 4 (ooo), 6 (ok), 10 (gap=3)
    let schedule: [(u64, u32, u32, Option<u16>); 7] = [
        (1, 1_700_000_000, 100, None),
        (2, 1_700_000_000, 250, Some(42)),
        (5, 1_700_000_000, 400, None),
        (5, 1_700_000_000, 405, None),
        (4, 1_700_000_000, 410, None),
        (6, 1_700_000_000, 500, None),
        (10, 1_700_000_001, 12, Some(100)),
    ];

    for (i, &(seq, sec, usec, vlan)) in schedule.iter().enumerate() {
        if i == 2 {
            pcap_le.push_packet(sec, usec - 50, &build_arp_frame());
        }
        let exch_ts = (sec as u64) * 1_000_000_000 + (usec as u64) * 1_000 - 150;
        let payload = build_feed_payload(seq, exch_ts, 0xCAFE_0000 + seq);
        let frame =
            build_eth_ipv4_udp_frame([10, 1, 2, 3], [239, 1, 2, 3], 12000, 24000, vlan, &payload);
        pcap_le.push_packet(sec, usec, &frame);
    }

    let path_le = write_temp_capture("le_us.pcap", &pcap_le.into_bytes());
    let mmap_le = MmapCapture::open(&path_le).expect("mmap le pcap");
    let mut engine = PacketIngestEngine::from_mmap(&mmap_le).expect("pcap cursor");
    assert_eq!(engine.format(), CaptureFormat::PcapMicrosecond);

    let mut collected = Vec::new();
    while let Some(desc) = engine.next_descriptor().expect(
        "next
desc",
    ) {
        collected.push(desc);
    }

    assert_eq!(collected.len(), 7);
    assert_eq!(engine.stats().skipped_non_udp, 1);
    assert_eq!(engine.stats().seq_gap_events, 2);
    assert_eq!(engine.stats().seq_dropped_packets, 5); // 2 + 3
    assert!(engine.recovery().book_is_stale());
    assert_eq!(
        engine.request_retransmission().unwrap().first_missing,
        SequenceNum(3)
    );

    // Verify microsecond -> nanosecond conversion, zero-copy payload, and flags.
    assert_eq!(
        collected[0].capture_ts,
        TimestampNs(1_700_000_000_000_100_000)
    );
    assert!(!collected[0].has_seq_gap());
    assert_eq!(collected[1].flags & FLAG_VLAN_TAGGED, FLAG_VLAN_TAGGED);
    assert!(collected[2].has_seq_gap());
    assert_eq!(collected[2].gap_count, 2);
    assert!(collected[3].is_duplicate());
    assert!(!collected[3].has_seq_gap());
    assert!(collected[4].is_out_of_order());
    assert!(!collected[4].has_seq_gap());
    assert!(!collected[5].has_seq_gap());
    assert!(collected[6].has_seq_gap());
    assert_eq!(collected[6].gap_count, 3);
    assert_eq!(
        collected[6].capture_ts,
        TimestampNs(1_700_000_001_000_012_000)
    );

    // Verify zero-copy payload slice points directly to original bytes inside mmap.
    let raw_payload = collected[6]
        .payload_slice(mmap_le.as_bytes())
        .expect("payload slice");
    assert_eq!(raw_payload.len(), 24);
    assert_eq!(
        u64::from_be_bytes(raw_payload[16..24].try_into().unwrap()),
        0xCAFE_0000 + 10
    );

    drop(mmap_le);
    let _ = fs::remove_file(&path_le);

    // --- 2. Big-Endian Nanosecond PCAP ---
    let mut pcap_be = SyntheticPcap::new(true, true);
    let payload = build_feed_payload(77, 1_700_000_002_123_456_700, 0xDEAD_BEEF);
    let frame = build_eth_ipv4_udp_frame(
        [192, 168, 1, 10],
        [239, 9, 9, 9],
        5000,
        6000,
        None,
        &payload,
    );
    pcap_be.push_packet(1_700_000_002, 123_456_789, &frame);

    let path_be = write_temp_capture("be_ns.pcap", &pcap_be.into_bytes());
    let mmap_be = MmapCapture::open(&path_be).expect("mmap be pcap");
    let mut engine_be = PacketIngestEngine::from_mmap(&mmap_be).expect("be cursor");
    assert_eq!(engine_be.format(), CaptureFormat::PcapNanosecond);

    let desc = engine_be.next_descriptor().expect("desc").expect(
        "one
packet",
    );
    assert_eq!(desc.capture_ts, TimestampNs(1_700_000_002_123_456_789));
    assert_eq!(desc.exchange_ts, TimestampNs(1_700_000_002_123_456_700));
    assert_eq!(desc.seq_num, SequenceNum(77));
    assert_eq!(desc.src_ip, u32::from_be_bytes([192, 168, 1, 10]));
    assert_eq!(desc.dst_port, 6000);
    assert_eq!(desc.payload_slice(mmap_be.as_bytes()).unwrap(), &payload);

    let mut aligned = PacketIngestEngine::from_mmap(&mmap_be).expect("aligned cursor");
    aligned.observe_clock_pair(
        TimestampNs(1_700_000_002_123_456_789),
        TimestampNs(1_700_000_002_123_457_000),
    );
    let normalized = aligned
        .next_aligned_descriptor()
        .expect("aligned descriptor")
        .expect("one aligned packet");
    assert_eq!(
        normalized.capture_ts,
        TimestampNs(1_700_000_002_123_457_000)
    );

    drop(mmap_be);
    let _ = fs::remove_file(&path_be);
}

#[test]
fn pcapng_le_and_be_tsresol_and_tsoffset() {
    for big_endian in [false, true] {
        let mut ng = SyntheticPcapNg::new(big_endian);
        // Interface 0: nanosecond precision (if_tsresol = 9) + 100s offset
        ng.push_idb(LINKTYPE_ETHERNET as u16, Some(9), Some(100));
        // Interface 1: default microsecond precision (if_tsresol absent)
        ng.push_idb(LINKTYPE_ETHERNET as u16, None, None);
        ng.push_dummy_isb();

        let p0 = build_feed_payload(100, 1_000_000_500, 1);
        let f0 = build_eth_ipv4_udp_frame([10, 0, 0, 1], [10, 0, 0, 2], 4000, 4001, None, &p0);
        ng.push_epb(0, 5_000_000_123, &f0);

        let p1 = build_feed_payload(101, 2_000_000_900, 2);
        let f1 = build_eth_ipv4_udp_frame([10, 0, 0, 1], [10, 0, 0, 2], 4000, 4001, Some(7), &p1);
        ng.push_epb(1, 2_000_001, &f1);

        let fname = if big_endian { "be.pcapng" } else { "le.pcapng" };
        let path = write_temp_capture(fname, &ng.into_bytes());
        let mmap = MmapCapture::open(&path).expect("mmap pcapng");

        let mut engine = PacketIngestEngine::from_mmap(&mmap).expect("pcapng engine");
        assert_eq!(engine.format(), CaptureFormat::PcapNg);

        let d0 = engine.next_descriptor().expect("d0").expect(
            "some
d0",
        );
        // 5_000_000_123 ns + 100_000_000_000 ns offset
        assert_eq!(d0.capture_ts, TimestampNs(105_000_000_123));
        assert_eq!(d0.seq_num, SequenceNum(100));
        assert_eq!(d0.payload_slice(mmap.as_bytes()).unwrap(), &p0);

        let d1 = engine.next_descriptor().expect("d1").expect(
            "some
d1",
        );
        // 2_000_001 us -> 2_000_001_000 ns
        assert_eq!(d1.capture_ts, TimestampNs(2_000_001_000));
        assert_eq!(d1.seq_num, SequenceNum(101));
        assert_eq!(d1.flags & FLAG_VLAN_TAGGED, FLAG_VLAN_TAGGED);
        assert_eq!(d1.payload_slice(mmap.as_bytes()).unwrap(), &p1);

        assert!(engine.next_descriptor().expect("eof").is_none());

        drop(mmap);
        let _ = fs::remove_file(&path);
    }
}

#[test]
fn spsc_zero_heap_100k_packet_mmap_pipeline() {
    const PACKET_COUNT: u64 = 100_000;
    const RING_CAP: usize = 1024;

    // --- Init Phase: build synthetic nanosecond PCAP file with periodic injected gaps ---
    let mut pcap = SyntheticPcap::new(false, true);
    let mut seq = 1u64;
    let mut expected_gaps = 0u64;
    let mut expected_dropped = 0u64;

    for i in 0..PACKET_COUNT {
        if i > 0 && (i % 10_000) == 0 {
            seq += 3; // Inject deterministic 3-packet sequence gap
            expected_gaps += 1;
            expected_dropped += 3;
        }
        let sec = 1_700_000_000u32 + (i / 1_000_000) as u32;
        let nsec = ((i % 1_000_000) * 500) as u32;
        let exch_ts = (sec as u64) * 1_000_000_000 + (nsec as u64);
        let payload = build_feed_payload(seq, exch_ts, i ^ 0x55AA_55AA_1234_5678);
        let frame = build_eth_ipv4_udp_frame(
            [172, 16, 0, 1],
            [239, 10, 20, 30],
            9001,
            9002,
            None,
            &payload,
        );
        pcap.push_packet(sec, nsec, &frame);
        seq += 1;
    }

    let path = write_temp_capture("stress_100k.pcap", &pcap.into_bytes());
    let mmap = MmapCapture::open(&path).expect("mmap 100k pcap");

    // Pre-allocate SPSC ring buffer inside ArenaMemory during Init.
    let arena = ArenaMemory::new(ArenaConfig::new(512 * 1024)).expect("arena");
    let rb: &mut SpscRingBuffer<PacketDescriptor, RING_CAP> =
        SpscRingBuffer::new_in(&arena).expect("spsc in arena");
    let (mut producer, mut consumer) = rb.split();

    let ready = Arc::new(AtomicUsize::new(0));
    let go = Arc::new(AtomicBool::new(false));
    let done = Arc::new(AtomicUsize::new(0));

    let capture_ref = &mmap;

    thread::scope(|scope| {
        let prod_ready = Arc::clone(&ready);
        let prod_go = Arc::clone(&go);
        let prod_done = Arc::clone(&done);
        let prod_handle = scope.spawn(move || {
            let mut engine = PacketIngestEngine::from_mmap(capture_ref).expect("engine init");
            prod_ready.fetch_add(1, Ordering::Release);
            while !prod_go.load(Ordering::Acquire) {
                spin_loop();
            }
            let stats = engine.ingest_all_into(&mut producer).expect("ingest");
            prod_done.fetch_add(1, Ordering::Release);
            stats
        });

        let cons_ready = Arc::clone(&ready);
        let cons_go = Arc::clone(&go);
        let cons_done = Arc::clone(&done);
        let cons_handle = scope.spawn(move || {
            let mut batch = [PacketDescriptor::default(); 64];
            let mut received = 0u64;
            let mut gaps_seen = 0u64;
            let mut dropped_seen = 0u64;
            let capture_bytes = capture_ref.as_bytes();

            cons_ready.fetch_add(1, Ordering::Release);
            while !cons_go.load(Ordering::Acquire) {
                spin_loop();
            }

            while received < PACKET_COUNT {
                let n = consumer.try_pop_batch(&mut batch);
                if n == 0 {
                    spin_loop();
                    continue;
                }
                for desc in &batch[..n] {
                    if desc.has_seq_gap() {
                        gaps_seen += 1;
                        dropped_seen += desc.gap_count as u64;
                    }
                    // Zero-copy verify payload bytes directly in mmap memory.
                    let payload = desc.payload_slice(capture_bytes).expect("valid mmap slice");
                    assert_eq!(payload.len(), BigEndianFeedHeader::HEADER_LEN + 8);
                    let body_tag = u64::from_be_bytes(payload[16..24].try_into().unwrap());
                    assert_eq!(body_tag, received ^ 0x55AA_55AA_1234_5678);
                    received += 1;
                }
            }

            cons_done.fetch_add(1, Ordering::Release);
            (received, gaps_seen, dropped_seen)
        });

        while ready.load(Ordering::Acquire) < 2 {
            spin_loop();
        }

        // Arm strict zero-allocation guard across the entire 100K-packet ingestion run.
        let _running = enter_running_scope();
        let before = snapshot_stats();
        go.store(true, Ordering::Release);

        while done.load(Ordering::Acquire) < 2 {
            spin_loop();
        }

        let after = snapshot_stats();
        assert_eq!(
            after.allocs, before.allocs,
            "heap allocation
during packet ingest"
        );
        assert_eq!(
            after.deallocs, before.deallocs,
            "heap deallocation
during packet ingest"
        );
        assert_eq!(after.violations, 0);
        drop(_running);

        let prod_stats = prod_handle.join().expect(
            "producer
panicked",
        );
        let (rx_count, rx_gaps, rx_dropped) = cons_handle.join().expect("consumer panicked");

        assert_eq!(prod_stats.descriptors_emitted, PACKET_COUNT);
        assert_eq!(rx_count, PACKET_COUNT);
        assert_eq!(prod_stats.seq_gap_events, expected_gaps);
        assert_eq!(rx_gaps, expected_gaps);
        assert_eq!(prod_stats.seq_dropped_packets, expected_dropped);
        assert_eq!(rx_dropped, expected_dropped);
    });

    drop(mmap);
    let _ = fs::remove_file(&path);
}
