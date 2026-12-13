#![allow(clippy::inconsistent_digit_grouping)]

use core::hint::spin_loop;
use core::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use core_types::{
    MarketEvent, OrderAction, OrderId, Price, Qty, SequenceNum, Side, SymbolId, TimestampNs,
};
use mem_infra::{enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory, SpscRingBuffer};
use std::thread;

mem_infra::install_alloc_guard!();

const TOTAL_EVENTS: u64 = 10_000_000;
const RING_CAPACITY: usize = 1024;
const MAX_BATCH: usize = 64;

#[inline(always)]
fn make_event(seq: u64) -> MarketEvent {
    let price_raw = 50_000_0000_0000i64 + ((seq & 0x3FFF) as i64) * 100;
    let qty_raw = ((seq & 0xFF) as i64 + 1) * 10_000_000;
    let side = if (seq & 1) == 0 { Side::Bid } else { Side::Ask };
    MarketEvent::new(
        TimestampNs(1_700_000_000_000_000_000 + seq * 25),
        TimestampNs(1_700_000_000_000_000_000 + seq * 25 + 7),
        SequenceNum(seq),
        OrderId(seq.wrapping_mul(0x9E37_79B9_7F4A_7C15)),
        Price::from_raw(price_raw),
        Qty::from_raw(qty_raw),
        SymbolId((seq & 0x0F) as u32),
        side,
        OrderAction::New,
        (seq & 0xFFFF) as u16,
    )
}

#[inline(always)]
fn fold_event(mut hash: u64, ev: &MarketEvent) -> u64 {
    hash ^= ev.seq_num.0;
    hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    hash ^= ev.order_id.0;
    hash = hash.wrapping_mul(0x0000_0100_0000_01B3);
    hash ^= (ev.price.raw() as u64) ^ (ev.qty.raw() as u64);
    hash.wrapping_mul(0x0000_0100_0000_01B3)
}

#[test]
fn stress_10m_events_high_contention_bit_exact_zero_heap() {
    // Allocate 64KB+ ring buffer directly inside ArenaMemory during Init.
    let arena = ArenaMemory::new(ArenaConfig::new(512 * 1024)).expect("arena");
    let rb: &mut SpscRingBuffer<MarketEvent, RING_CAPACITY> =
        SpscRingBuffer::new_in(&arena).expect("spsc in arena");

    let (mut producer, mut consumer) = rb.split();

    let ready_count = AtomicUsize::new(0);
    let go = AtomicBool::new(false);
    let release = AtomicBool::new(false);
    let done_count = AtomicUsize::new(0);

    let mut producer_digest = 0u64;
    let mut consumer_digest = 0u64;

    thread::scope(|scope| {
        let p_handle = scope.spawn(|| {
            let mut batch = [make_event(0); MAX_BATCH];
            let mut digest = 0xCBF2_9CE4_8422_2325u64;

            ready_count.fetch_add(1, Ordering::Release);
            while !go.load(Ordering::Acquire) {
                spin_loop();
            }

            let mut seq = 0u64;
            let mut stride_idx = 0usize;
            while seq < TOTAL_EVENTS {
                // Alternate single pushes and irregular batch sizes (1..=64) to stress wrap-around.
                let batch_len = match stride_idx & 7 {
                    0 => 1,
                    1 => 7,
                    2 => 16,
                    3 => 31,
                    4 => 64,
                    5 => 3,
                    6 => 29,
                    _ => 48,
                };
                stride_idx = stride_idx.wrapping_add(1);

                let remaining = (TOTAL_EVENTS - seq) as usize;
                let n = batch_len.min(remaining);

                if n == 1 {
                    let mut ev = make_event(seq);
                    digest = fold_event(digest, &ev);
                    loop {
                        match producer.try_push(ev) {
                            Ok(()) => break,
                            Err(returned) => {
                                ev = returned;
                                spin_loop();
                            }
                        }
                    }
                    seq += 1;
                } else {
                    for slot in batch.iter_mut().take(n) {
                        let ev = make_event(seq);
                        digest = fold_event(digest, &ev);
                        *slot = ev;
                        seq += 1;
                    }

                    let mut offset = 0;
                    while offset < n {
                        let written = producer.try_push_batch(&batch[offset..n]);
                        if written == 0 {
                            spin_loop();
                        } else {
                            offset += written;
                        }
                    }
                }
            }

            done_count.fetch_add(1, Ordering::Release);
            while !release.load(Ordering::Acquire) {
                spin_loop();
            }
            digest
        });

        let c_handle = scope.spawn(|| {
            let mut batch = [make_event(0); MAX_BATCH];
            let mut digest = 0xCBF2_9CE4_8422_2325u64;

            ready_count.fetch_add(1, Ordering::Release);
            while !go.load(Ordering::Acquire) {
                spin_loop();
            }

            let mut expected_seq = 0u64;
            let mut stride_idx = 0usize;
            while expected_seq < TOTAL_EVENTS {
                // Intentionally use different batch sizes than producer to maximize split/merge contention.
                let req = match stride_idx & 7 {
                    0 => 1,
                    1 => 13,
                    2 => 64,
                    3 => 5,
                    4 => 37,
                    5 => 2,
                    6 => 51,
                    _ => 19,
                };
                stride_idx = stride_idx.wrapping_add(1);

                if req == 1 {
                    let ev = loop {
                        if let Some(ev) = consumer.try_pop() {
                            break ev;
                        }
                        spin_loop();
                    };
                    assert_eq!(
                        ev,
                        make_event(expected_seq),
                        "event
mismatch at seq {expected_seq}"
                    );
                    digest = fold_event(digest, &ev);
                    expected_seq += 1;
                } else {
                    let got = loop {
                        let n = consumer.try_pop_batch(&mut batch[..req]);
                        if n > 0 {
                            break n;
                        }
                        spin_loop();
                    };
                    for ev in batch.iter().take(got) {
                        assert_eq!(
                            *ev,
                            make_event(expected_seq),
                            "batch mismatch at seq {expected_seq}"
                        );
                        digest = fold_event(digest, ev);
                        expected_seq += 1;
                    }
                }
            }

            assert!(consumer.try_pop().is_none());
            done_count.fetch_add(1, Ordering::Release);
            while !release.load(Ordering::Acquire) {
                spin_loop();
            }
            digest
        });

        // Wait until both threads are parked at the gate before arming SimAllocGuard.
        while ready_count.load(Ordering::Acquire) < 2 {
            spin_loop();
        }

        let _running = enter_running_scope();
        let stats_before = snapshot_stats();
        go.store(true, Ordering::Release);

        while done_count.load(Ordering::Acquire) < 2 {
            spin_loop();
        }

        let stats_during = snapshot_stats();
        drop(_running);
        release.store(true, Ordering::Release);
        producer_digest = p_handle.join().expect("producer panicked");
        consumer_digest = c_handle.join().expect("consumer panicked");
        let stats_after = stats_during;
        assert_eq!(
            stats_after.allocs, stats_before.allocs,
            "heap allocation occurred during 10M SPSC transfer"
        );
        assert_eq!(
            stats_after.deallocs, stats_before.deallocs,
            "heap deallocation occurred during 10M SPSC transfer"
        );
        assert_eq!(stats_after.violations, 0);
    });

    assert_eq!(producer_digest, consumer_digest);
    assert!(rb.is_empty());
}
