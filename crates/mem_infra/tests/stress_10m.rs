use core::mem::{align_of, size_of};
use mem_infra::{
    enter_running_scope, snapshot_stats, ArenaConfig, ArenaMemory, SlabAllocator, SlabIndex,
    SlabSlot, CACHE_LINE_SIZE,
};

mem_infra::install_alloc_guard!();

const CYCLES: u64 = 10_000_000;
const SLAB_CAPACITY: u32 = 4096;
const SEED: u64 = 0x9E37_79B9_7F4A_7C15;

/// Representative 64-byte intrusive LOB order node.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct SimOrderNode {
    order_id: u64,
    price_raw: i64,
    qty_raw: i64,
    ts_ns: u64,
    next_idx: u32,
    prev_idx: u32,
    symbol_id: u32,
    side_and_flags: u32,
    _pad: [u8; 16],
}

const _: () = {
    assert!(size_of::<SimOrderNode>() == 64);
    assert!(align_of::<SimOrderNode>() == 64);
    assert!(size_of::<SlabSlot<SimOrderNode>>() == 64);
    assert!(align_of::<SlabSlot<SimOrderNode>>() == 64);
};

/// Deterministic SplitMix64 PRNG (zero OS entropy, zero floats).
#[inline(always)]
fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

#[inline(always)]
fn fnv1a_mix(mut hash: u64, value: u64) -> u64 {
    hash ^= value;
    hash.wrapping_mul(0x0000_0100_0000_01B3)
}

fn execute_10m_deterministic_run(seed: u64) -> (u64, u64, u64) {
    // All memory pre-allocated in Init phase from one contiguous mmap arena.
    let arena = ArenaMemory::new(ArenaConfig::new(4 * 1024 * 1024)).expect("mmap arena");
    let mut slab: SlabAllocator<'_, SimOrderNode> = SlabAllocator::new_in(&arena, SLAB_CAPACITY)
        .expect(
            "slab
init",
        );

    // Pre-allocate active-handle scratch array inside the same arena (zero heap touches).
    let handles_ptr = arena
        .alloc_zeroed_array::<SlabIndex, CACHE_LINE_SIZE>(SLAB_CAPACITY as usize)
        .expect("handle scratch array");

    // SAFETY: Exclusively owned, zero-initialized region of `SLAB_CAPACITY` `u32` elements.
    let active_handles: &mut [SlabIndex] =
        unsafe { core::slice::from_raw_parts_mut(handles_ptr.as_ptr(), SLAB_CAPACITY as usize) };

    let mut active_len: usize = 0;
    let mut rng = seed;
    let mut state_hash: u64 = 0xCBF2_9CE4_8422_2325;
    let mut alloc_ops: u64 = 0;
    let mut free_ops: u64 = 0;

    // Enter strict zero-allocation Running state.
    let _running = enter_running_scope();
    let stats_before = snapshot_stats();

    for cycle in 0..CYCLES {
        let r = splitmix64(&mut rng);
        let should_alloc = if active_len == 0 {
            true
        } else if active_len == SLAB_CAPACITY as usize {
            false
        } else {
            (r & 1) == 0
        };

        if should_alloc {
            let node = SimOrderNode {
                order_id: cycle,
                price_raw: ((r >> 16) & 0xFFFF_FFFF) as i64,
                qty_raw: ((r & 0xFFFF) as i64) + 1,
                ts_ns: cycle.wrapping_mul(37),
                next_idx: u32::MAX,
                prev_idx: u32::MAX,
                symbol_id: (r & 0xFF) as u32,
                side_and_flags: ((r >> 8) & 1) as u32,
                _pad: [0u8; 16],
            };

            let idx = slab.alloc(node).expect("slab alloc failed");
            active_handles[active_len] = idx;
            active_len += 1;
            alloc_ops += 1;

            // Touch live node in-place and fold into deterministic state digest.
            let slot_ref = slab.get_mut(idx).expect("occupied slot");
            slot_ref.qty_raw = slot_ref.qty_raw.wrapping_add(1);
            state_hash = fnv1a_mix(state_hash, ((idx as u64) << 32) ^ (slot_ref.qty_raw as u64));
        } else {
            let pick = (r as usize) % active_len;
            let idx = active_handles[pick];
            active_len -= 1;
            active_handles[pick] = active_handles[active_len];

            let price = slab
                .get(idx)
                .expect(
                    "live slot before
free",
                )
                .price_raw as u64;
            slab.free(idx).expect("slab free failed");
            free_ops += 1;

            state_hash = fnv1a_mix(state_hash, (idx as u64) ^ price);
        }
    }

    // Drain all remaining active slots while still inside Running state.
    while active_len > 0 {
        active_len -= 1;
        let idx = active_handles[active_len];
        slab.free(idx).expect("drain free failed");
        free_ops += 1;
        state_hash = fnv1a_mix(state_hash, idx as u64);
    }

    assert!(slab.is_empty());
    assert_eq!(alloc_ops, free_ops);

    let stats_after = snapshot_stats();
    assert_eq!(
        stats_after.allocs, stats_before.allocs,
        "heap allocation occurred during Running phase"
    );
    assert_eq!(
        stats_after.deallocs, stats_before.deallocs,
        "heap deallocation occurred during Running phase"
    );
    assert_eq!(stats_after.violations, 0);

    // Verify deterministic zeroing of tail bytes across all released slots.
    for i in 0..SLAB_CAPACITY {
        let bytes = slab.inspect_free_slot_bytes(i).expect(
            "free
slot",
        );
        assert!(bytes[4..].iter().all(|&b| b == 0));
    }

    drop(_running);
    (state_hash, alloc_ops, free_ops)
}

#[test]
fn stress_10m_cycles_zero_heap_and_bit_exact_determinism() {
    let (hash_a, allocs_a, frees_a) = execute_10m_deterministic_run(SEED);
    let (hash_b, allocs_b, frees_b) = execute_10m_deterministic_run(SEED);

    assert_eq!(
        hash_a, hash_b,
        "non-deterministic slab behavior
detected"
    );
    assert_eq!(allocs_a, allocs_b);
    assert_eq!(frees_a, frees_b);
    assert!(allocs_a + frees_a >= CYCLES);
}
