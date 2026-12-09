use core::marker::PhantomData;
use core::mem::size_of;
use core::ptr::NonNull;
use core_types::OrderId;
use mem_infra::{ArenaMemory, MemError, SlabIndex, CACHE_LINE_SIZE};

#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct MapSlot {
     key: u64,
     value: SlabIndex,
     /// `0` = empty slot; `>= 1` = occupied with probe distance `psl - 1`.
     psl: u32,
}

const _: () = {
     assert!(size_of::<MapSlot>() == 16);
};

#[inline(always)]
const fn hash_order_id(key: u64) -> usize {
     let mut x = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
     x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
     x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
     (x ^ (x >> 31)) as usize
}

/// Fixed-capacity Robin Hood open-addressing flat hash map (`OrderId -> SlabIndex`)
/// backed by `ArenaMemory` with backward-shift deletion and zero dynamic resizing.
pub struct OrderMap<'arena> {
     slots: NonNull<MapSlot>,
     capacity: usize,
     mask: usize,
     len: usize,
     max_load: usize,
     _marker: PhantomData<&'arena mut [MapSlot]>,
}

// SAFETY: Exclusively owns its arena slice for `'arena`. unsafe impl Send for OrderMap<'_> {}

impl<'arena> OrderMap<'arena> {
    /// Calculates the exact power-of-two slot capacity required for `max_entries` at <= 50% load.
    #[inline]
    #[must_use]
    pub const fn table_capacity_for(max_entries: usize) -> usize {
        let min_slots = max_entries.saturating_mul(2);
        if min_slots <= 16 {
            16
        } else {
            min_slots.next_power_of_two()
        }
    }

    #[inline]
    #[must_use]
    pub const fn required_bytes(max_entries: usize) -> usize {
        Self::table_capacity_for(max_entries) * size_of::<MapSlot>()
    }

    /// Carves the flat map out of `arena` during `SimPhase::Init`.
    pub fn new_in(arena: &'arena ArenaMemory, max_entries: usize) ->
Result<Self, MemError> {
        if max_entries == 0 {
            return Err(MemError::ZeroCapacity);
        }
        let capacity = Self::table_capacity_for(max_entries);
        let slots = arena.alloc_zeroed_array::<MapSlot,
CACHE_LINE_SIZE>(capacity)?;
        Ok(Self {
            slots,
            capacity,
            mask: capacity - 1,
            len: 0,
            max_load: max_entries,
            _marker: PhantomData,
        })
    }

    #[inline]
    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    /// O(1) expected lookup with Robin Hood early exit.
    #[inline]
    #[must_use]
    pub fn get(&self, order_id: OrderId) -> Option<SlabIndex> {
        let key = order_id.0;
        let mut idx = hash_order_id(key) & self.mask;
        let mut psl = 1u32;

         loop {
             // SAFETY: `idx <= self.mask < self.capacity`.
             let slot = unsafe { *self.slots.as_ptr().add(idx) };
             if slot.psl == 0 || psl > slot.psl {
                 return None;
             }
             if slot.key == key {
                 return Some(slot.value);
             }
             idx = (idx + 1) & self.mask;
             psl += 1;
         }
    }

    /// Inserts `(order_id, slab_idx)` using Robin Hood displacement.
    /// Returns `Ok(true)` on insert, `Ok(false)` if `order_id` already exists (no mutation),
    /// or `Err(())` if the fixed `max_load` capacity is exhausted.
    #[inline]
    pub fn insert(&mut self, order_id: OrderId, slab_idx: SlabIndex)
-> Result<bool, ()> {
        if self.len >= self.max_load {
            return Err(());
        }

        let key = order_id.0;
        let mut idx = hash_order_id(key) & self.mask;
        let mut incoming = MapSlot {
            key,
            value: slab_idx,
            psl: 1,
        };
        let mut displaced = false;

        loop {
            // SAFETY: `idx <= self.mask < self.capacity`.
            let slot_ptr = unsafe { self.slots.as_ptr().add(idx) };
            let cur = unsafe { *slot_ptr };

            if cur.psl == 0 {
                // SAFETY: Exclusive `&mut self` and in-bounds `idx`.
                unsafe {
                    *slot_ptr = incoming;
                }
                self.len += 1;
                return Ok(true);
            }

            // Duplicate can only be encountered before the first Robin Hood steal.
            if !displaced && cur.key == incoming.key {
                return Ok(false);
            }

            if incoming.psl > cur.psl {
                // SAFETY: Exclusive `&mut self` and in-bounds `idx`.
                unsafe {
                    *slot_ptr = incoming;
                }
                incoming = cur;
                displaced = true;
            }

            idx = (idx + 1) & self.mask;
            incoming.psl += 1;
        }
    }

    /// O(1) expected removal using backward-shift deletion (zero tombstones).
    #[inline]
    pub fn remove(&mut self, order_id: OrderId) -> Option<SlabIndex> {
        let key = order_id.0;
        let mut idx = hash_order_id(key) & self.mask;
        let mut psl = 1u32;

        loop {
            // SAFETY: `idx <= self.mask < self.capacity`.
            let slot = unsafe { *self.slots.as_ptr().add(idx) };
            if slot.psl == 0 || psl > slot.psl {
                 return None;
            }
            if slot.key == key {
                 let removed_val = slot.value;
                 // Backward-shift all displaced entries belonging to this cluster.
                 loop {
                     let next_idx = (idx + 1) & self.mask;
                     // SAFETY: Both `idx` and `next_idx` are `< self.capacity`.
                     unsafe {
                         let next_slot =
*self.slots.as_ptr().add(next_idx);
                         if next_slot.psl <= 1 {
                             *self.slots.as_ptr().add(idx) =
MapSlot::default();
                             break;
                         }
                         *self.slots.as_ptr().add(idx) = MapSlot {
                             key: next_slot.key,
                             value: next_slot.value,
                             psl: next_slot.psl - 1,
                         };
                     }
                     idx = next_idx;
                 }
                 self.len -= 1;
                 return Some(removed_val);
            }
            idx = (idx + 1) & self.mask;
            psl += 1;
        }
    }
}
