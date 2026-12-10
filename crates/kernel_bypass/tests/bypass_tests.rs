use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core_types::TimestampNs;
use kernel_bypass::{
    cpulist_contains, rdtscp, BypassIngestRunner, MmapPcapSource, PacketSource, StaticPacketSource,
    TscCalibrator,
};
use mem_infra::{enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory, SpscRingBuffer};
use packet_ingest::{MmapCapture, PacketDescriptor, LINKTYPE_ETHERNET};
use std::fs;
use std::path::PathBuf;
use std::thread;

mem_infra::install_alloc_guard!();

fn build_synthetic_pcap(packet_count: u64) -> Vec<u8> {
    let mut buf = Vec::with_capacity((24 + packet_count as usize * 96).max(1024));
    // Little-endian nanosecond PCAP global header
    buf.extend_from_slice(&0xA1B2_3C4Du32.to_le_bytes());
    buf.extend_from_slice(&2u16.to_le_bytes());
    buf.extend_from_slice(&4u16.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&0u32.to_le_bytes());
    buf.extend_from_slice(&65535u32.to_le_bytes());
    buf.extend_from_slice(&LINKTYPE_ETHERNET.to_le_bytes());

    let mut seq = 1u64;
    for i in 0..packet_count {
        if i > 0 && i % 2_500 == 0 {
            seq += 2; // Deterministic 2-packet gap
        }
        let sec = 1_700_000_000u32;
        let nsec = (i * 250) as u32;
        let exch_ts = (sec as u64) * 1_000_000_000 + nsec as u64;

        let mut payload = [0u8; 24];
        payload[0..8].copy_from_slice(&seq.to_be_bytes());
        payload[8..16].copy_from_slice(&exch_ts.to_be_bytes());
        payload[16..24].copy_from_slice(&(i ^ 0xA5A5_1234_5678_9ABC).to_be_bytes());

        let udp_len = (8 + payload.len()) as u16;
        let ip_len = (20 + udp_len as usize) as u16;

        let mut frame = Vec::with_capacity(14 + ip_len as usize);
        frame.extend_from_slice(&[0x01, 0x00, 0x5E, 0x00, 0x01, 0x01]);
        frame.extend_from_slice(&[0x00, 0x1B, 0x21, 0x01, 0x02, 0x03]);
        frame.extend_from_slice(&0x0800u16.to_be_bytes()); // IPv4
        frame.push(0x45);
        frame.push(0x00);
        frame.extend_from_slice(&ip_len.to_be_bytes());
        frame.extend_from_slice(&0x1111u16.to_be_bytes());
        frame.extend_from_slice(&0x4000u16.to_be_bytes());
        frame.push(64);
        frame.push(17); // UDP
        frame.extend_from_slice(&0u16.to_be_bytes());
        frame.extend_from_slice(&[10, 0, 0, 1]);
        frame.extend_from_slice(&[239, 1, 2, 3]);
        frame.extend_from_slice(&9000u16.to_be_bytes());
        frame.extend_from_slice(&9001u16.to_be_bytes());
        frame.extend_from_slice(&udp_len.to_be_bytes());
        frame.extend_from_slice(&0u16.to_be_bytes());
        frame.extend_from_slice(&payload);

        buf.extend_from_slice(&sec.to_le_bytes());
        buf.extend_from_slice(&nsec.to_le_bytes());
        buf.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        buf.extend_from_slice(&(frame.len() as u32).to_le_bytes());
        buf.extend_from_slice(&frame);
        seq += 1;
    }

    buf
}

fn write_temp_pcap(name: &str, bytes: &[u8]) -> PathBuf {
    let mut path = std::env::temp_dir();
    path.push(format!("kb_test_{}_{}", std::process::id(), name));
    fs::write(&path, bytes).expect("write temp pcap");
    path
}

#[test]
fn tsc_calibrator_fixed_point_accuracy_and_monotonicity() {
    // Deterministic frequency tests across 2.0 GHz, 3.0 GHz, 3.7 GHz, 4.8 GHz
    for hz in [
        2_000_000_000u64,
        3_000_000_000,
        3_700_000_000,
        4_800_000_000,
    ] {
        let cal = TscCalibrator::from_hz(hz, 1_000_000, 5_000_000_000).expect("from_hz");
        // Exactly 1 second of cycles must convert to 1_000_000_000 ns within +/- 1 ns.
        let one_sec_ns = cal.cycles_to_ns(hz);
        assert!(
            one_sec_ns.abs_diff(1_000_000_000) <= 1,
            "hz={hz}: expected ~1e9 ns, got {one_sec_ns}"
        );

        let ts = cal.tsc_to_timestamp(1_000_000 + hz / 1_000);
        assert!(ts.as_nanos().abs_diff(5_001_000_000) <= 1);
    }

    // Live hardware calibration & zero-syscall hot-path read
    let live_cal = TscCalibrator::calibrate(10).expect("live calibration");
    assert!(live_cal.tsc_hz > 0);
    let t0 = live_cal.now_ns();
    let c0 = rdtscp();
    for _ in 0..10_000 {
        spin_loop();
    }
    let c1 = rdtscp();
    let t1 = live_cal.now_ns();
    assert!(c1 >= c0);
    assert!(t1 >= t0);
}

#[test]
fn linux_cpulist_parser_and_optional_pinning_numa() {
    assert!(cpulist_contains("0-3,8-11\n", 0));
    assert!(cpulist_contains("0-3,8-11\n", 3));
    assert!(!cpulist_contains("0-3,8-11\n", 4));
    assert!(cpulist_contains("0-3,8-11\n", 10));
    assert!(cpulist_contains("7", 7));
    assert!(!cpulist_contains("7", 6));

    #[cfg(target_os = "linux")]
    {
        if let Some(cpu) = kernel_bypass::current_cpu_id() {
            // Pinning to the core we are already allowed to run on should succeed in standard Linux environments.
            if kernel_bypass::pin_current_thread_to_core(cpu).is_ok() {
                if let Some(node) = kernel_bypass::core_numa_node(cpu) {
                    assert!(kernel_bypass::verify_numa_locality(cpu, node).is_ok());
                }
            }
        }
    }
}

#[test]
fn static_dispatch_mmap_pcap_to_spsc_zero_heap() {
    const PACKETS: u64 = 10_000;
    const RING_CAP: usize = 512;

    let raw_pcap = build_synthetic_pcap(PACKETS);
    let path = write_temp_pcap("static_dispatch.pcap", &raw_pcap);
    let mmap = MmapCapture::open(&path).expect("mmap capture");

    let arena = ArenaMemory::new(ArenaConfig::new(256 * 1024)).expect("arena");
    let rb: &mut SpscRingBuffer<PacketDescriptor, RING_CAP> =
        SpscRingBuffer::new_in(&arena).expect("spsc");
    let (mut producer, mut consumer) = rb.split();

    let ready = AtomicUsize::new(0);
    let go = AtomicBool::new(false);
    let release = AtomicBool::new(false);
    let done = AtomicUsize::new(0);

    let capture_ref = &mmap;

    thread::scope(|scope| {
        let p_ready = &ready;
        let p_go = &go;
        let p_release = &release;
        let p_done = &done;
        let p_handle = scope.spawn(move || {
            // Wrap MmapPcapSource inside StaticPacketSource enum (zero dyn vtable overhead).
            let src = StaticPacketSource::MmapPcap(
                MmapPcapSource::from_mmap(capture_ref).expect("mmap source"),
            );
            let mut runner = BypassIngestRunner::new(src);

            p_ready.fetch_add(1, Ordering::Release);
            while !p_go.load(Ordering::Acquire) {
                spin_loop();
            }

            let stats = runner.run_until_exhausted(&mut producer).expect("run");
            assert!(runner.source().is_exhausted());
            drop(runner);
            p_done.fetch_add(1, Ordering::Release);
            while !p_release.load(Ordering::Acquire) {
                spin_loop();
            }
            stats
        });

        let c_ready = &ready;
        let c_go = &go;
        let c_release = &release;
        let c_done = &done;
        let c_handle = scope.spawn(move || {
            let mut batch = [PacketDescriptor::default(); 64];
            let mut count = 0u64;
            let mut gaps = 0u64;
            let bytes = capture_ref.as_bytes();

            c_ready.fetch_add(1, Ordering::Release);
            while !c_go.load(Ordering::Acquire) {
                spin_loop();
            }

            while count < PACKETS {
                let n = consumer.try_pop_batch(&mut batch);
                if n == 0 {
                    spin_loop();
                    continue;
                }
                for desc in &batch[..n] {
                    if desc.has_seq_gap() {
                        gaps += 1;
                    }
                    let payload = desc.payload_slice(bytes).expect("zero-copy slice");
                    assert_eq!(payload.len(), 24);
                    let tag = u64::from_be_bytes(payload[16..24].try_into().unwrap());
                    assert_eq!(tag, count ^ 0xA5A5_1234_5678_9ABC);
                    assert_eq!(
                        desc.capture_ts,
                        TimestampNs(1_700_000_000_000_000_000 + count * 250)
                    );
                    count += 1;
                }
            }

            c_done.fetch_add(1, Ordering::Release);
            while !c_release.load(Ordering::Acquire) {
                spin_loop();
            }
            (count, gaps)
        });

        while ready.load(Ordering::Acquire) < 2 {
            spin_loop();
        }

        let _running = enter_running_scope();
        let before = snapshot_stats();
        go.store(true, Ordering::Release);

        while done.load(Ordering::Acquire) < 2 {
            spin_loop();
        }

        let during = snapshot_stats();
        drop(_running);
        release.store(true, Ordering::Release);
        let stats = p_handle.join().expect("producer panicked");
        let (rx_count, rx_gaps) = c_handle.join().expect("consumer panicked");
        assert_eq!(
            during.allocs, before.allocs,
            "heap allocation during Running phase"
        );
        assert_eq!(
            during.deallocs, before.deallocs,
            "heap deallocation during Running phase"
        );
        assert_eq!(during.violations, 0);

        assert_eq!(stats.descriptors_published, PACKETS);
        assert_eq!(rx_count, PACKETS);
        assert_eq!(stats.seq_gap_events, 3);
        assert_eq!(rx_gaps, 3);
        assert_eq!(stats.seq_dropped_packets, 6);
    });

    drop(mmap);
    let _ = fs::remove_file(&path);
}

#[cfg(feature = "dpdk")]
#[test]
fn dpdk_ffi_signatures_compile_verified() {
    use kernel_bypass::ffi_dpdk::*;

    let _rx_burst: unsafe extern "C" fn(u16, u16, *mut *mut rte_mbuf, u16) -> u16 =
        kb_rte_eth_rx_burst;
    let _mtod: unsafe extern "C" fn(*const rte_mbuf) -> *const u8 = kb_rte_pktmbuf_mtod;
    let _free_bulk: unsafe extern "C" fn(*mut *mut rte_mbuf, u32) = kb_rte_pktmbuf_free_bulk;
    let _ring_enq: unsafe extern "C" fn(
        *mut rte_ring,
        *const *mut core::ffi::c_void,
        u32,
        *mut u32,
    ) -> u32 = kb_rte_ring_enqueue_burst;
    let _ring_deq: unsafe extern "C" fn(
        *mut rte_ring,
        *mut *mut core::ffi::c_void,
        u32,
        *mut u32,
    ) -> u32 = kb_rte_ring_dequeue_burst;

    // Confirm DpdkPollSource satisfies static PacketSource bound at compile time.
    fn assert_packet_source<S: PacketSource>() {}
    assert_packet_source::<kernel_bypass::DpdkPollSource>();
}

#[cfg(feature = "ef_vi")]
#[test]
fn efvi_ffi_signatures_compile_verified() {
    fn assert_packet_source<S: PacketSource>() {}
    assert_packet_source::<kernel_bypass::EfViPollSource>();
}
