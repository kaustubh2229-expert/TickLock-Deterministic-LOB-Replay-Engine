use crate::{ArenaMemory, MemError, CACHE_LINE_SIZE};
use core::marker::PhantomData;
use core::mem::{align_of, needs_drop, size_of, ManuallyDrop};
use core::ptr::{self, NonNull};

/// Stable 32-bit handle identifying a slot inside `SlabAllocator<T>`.
pub type SlabIndex = u32;

/// Intrusive free-list terminator sentinel.
pub const FREE_LIST_END: SlabIndex = u32::MAX;

#[repr(C)]
union SlotData<T> {
    next_free: SlabIndex,
    value: ManuallyDrop<T>,
}

/// Cache-line-aligned intrusive slab slot.
#[repr(C, align(64))]
pub struct SlabSlot<T> {
    data: SlotData<T>,
}

struct AssertSlabSlot<T>(PhantomData<T>);
impl<T> AssertSlabSlot<T> {
    const VALID: () = {
         assert!(
               align_of::<T>() <= CACHE_LINE_SIZE,
               "SlabAllocator<T> requires align_of::<T>() <= 64"
         );
         assert!(
               align_of::<SlabSlot<T>>() == CACHE_LINE_SIZE,
               "SlabSlot<T> must be 64-byte aligned"
         );
         assert!(
               size_of::<SlabSlot<T>>() % CACHE_LINE_SIZE == 0,
               "SlabSlot<T> stride must be a multiple of 64 bytes"
         );
    };
}

/// Fixed-capacity, cache-line-aligned intrusive free-list allocator backed by `ArenaMemory`.
pub struct SlabAllocator<'arena, T> {
    slots: NonNull<SlabSlot<T>>,
    occupied: NonNull<u64>,
    capacity: u32,
   bitset_words: usize,
   len: u32,
   free_head: SlabIndex,
   _marker: PhantomData<&'arena mut [SlabSlot<T>]>,
}

// SAFETY: `SlabAllocator` holds exclusive access to its disjoint slice of slots and occupancy
// bitset within `ArenaMemory` for lifetime `'arena`. unsafe impl<'arena, T: Send> Send for SlabAllocator<'arena, T> {}

impl<'arena, T> SlabAllocator<'arena, T> {
    /// Carves a fixed-capacity slab and its occupancy bitset out of `arena`.
    /// Must be called during `SimPhase::Init`.
    pub fn new_in(arena: &'arena ArenaMemory, capacity: u32) ->
Result<Self, MemError> {
        let () = AssertSlabSlot::<T>::VALID;

        if capacity == 0 || capacity == FREE_LIST_END {
            return Err(MemError::InvalidCapacity);
        }

        let cap_usize = capacity as usize;
        let bitset_words = cap_usize
            .checked_add(63)
            .ok_or(MemError::ArithmeticOverflow)?
            / 64;

        let slots = arena.alloc_zeroed_array::<SlabSlot<T>,
CACHE_LINE_SIZE>(cap_usize)?;
        let occupied = arena.alloc_zeroed_array::<u64,
CACHE_LINE_SIZE>(bitset_words)?;

        // Deterministically thread intrusive free list: 0 -> 1 -> ... -> (capacity - 1) -> FREE_LIST_END.
        for i in 0..capacity {
            let next = if i + 1 < capacity {
                i + 1
            } else {
                FREE_LIST_END
            };
            // SAFETY: `i < capacity`; slot was zeroed by `alloc_zeroed_array` and is exclusively owned.
            unsafe {
                let slot = slots.as_ptr().add(i as usize);
                (*slot).data.next_free = next;
            }
         }

         Ok(Self {
             slots,
             occupied,
             capacity,
             bitset_words,
             len: 0,
             free_head: 0,
             _marker: PhantomData,
         })
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> u32 {
        self.capacity
    }

    #[inline]
    #[must_use]
    pub const fn len(&self) -> u32 {
        self.len
    }

    #[inline]
    #[must_use]
    pub const fn free_count(&self) -> u32 {
        self.capacity - self.len
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    #[must_use]
    pub const fn is_full(&self) -> bool {
        self.len == self.capacity
    }

    #[inline]
    #[must_use]
    pub fn is_occupied(&self, index: SlabIndex) -> bool {
        if index >= self.capacity {
            return false;
         }
         let word_idx = (index as usize) >> 6;
         let bit_mask = 1u64 << (index & 63);
         // SAFETY: `index < self.capacity` implies `word_idx < self.bitset_words`.
         unsafe { (*self.occupied.as_ptr().add(word_idx) & bit_mask) !=
0 }
     }

     /// O(1) allocation popping from the intrusive free-list head.
     #[inline]
     pub fn alloc(&mut self, value: T) -> Result<SlabIndex, MemError> {
         let idx = self.free_head;
         if idx == FREE_LIST_END {
             return Err(MemError::SlabExhausted);
         }

         let word_idx = (idx as usize) >> 6;
         let bit_mask = 1u64 << (idx & 63);

         // SAFETY:
         // - `idx` comes from the verified free list so `idx < self.capacity` and is currently free.
         // - Clearing `next_free` before writing `value` ensures zero residual free-list bytes in padding.
         unsafe {
             let slot = self.slots.as_ptr().add(idx as usize);
             self.free_head = (*slot).data.next_free;
             (*slot).data.next_free = 0;
             ptr::write(&mut (*slot).data.value,
ManuallyDrop::new(value));
             *self.occupied.as_ptr().add(word_idx) |= bit_mask;
         }

         self.len += 1;
         Ok(idx)
     }

     /// O(1) release: drops `T`, deterministically zero-initializes the entire cache-line slot,
     /// and pushes `index` back onto the intrusive free-list head.
     #[inline]
     pub fn free(&mut self, index: SlabIndex) -> Result<(), MemError> {
         if index >= self.capacity {
             return Err(MemError::InvalidIndex(index));
         }

         let word_idx = (index as usize) >> 6;
       let bit_mask = 1u64 << (index & 63);

        // SAFETY: `index < self.capacity` guarantees both `occupied` and `slots` offsets are in-bounds.
        unsafe {
            let word_ptr = self.occupied.as_ptr().add(word_idx);
            if (*word_ptr & bit_mask) == 0 {
                 return Err(MemError::DoubleFree(index));
            }
            *word_ptr &= !bit_mask;

            let slot = self.slots.as_ptr().add(index as usize);
            if needs_drop::<T>() {
                 ManuallyDrop::drop(&mut (*slot).data.value);
            }

            // Deterministic full-slot zeroing on release before threading intrusive next_free link.
            ptr::write_bytes(slot, 0, 1);
            (*slot).data.next_free = self.free_head;
        }

        self.free_head = index;
        self.len -= 1;
        Ok(())
    }

    /// O(1) shared lookup by `u32` handle.
    #[inline]
    #[must_use]
    pub fn get(&self, index: SlabIndex) -> Option<&T> {
        if !self.is_occupied(index) {
            return None;
        }
        // SAFETY: Occupancy bit guarantees `index < self.capacity` and initialized `value`.
        unsafe {
            let slot = self.slots.as_ptr().add(index as usize);
            Some(&(*slot).data.value)
        }
    }

    /// O(1) mutable lookup by `u32` handle.
    #[inline]
    #[must_use]
    pub fn get_mut(&mut self, index: SlabIndex) -> Option<&mut T> {
        if !self.is_occupied(index) {
            return None;
        }
        // SAFETY: Occupancy bit guarantees `index < self.capacity` and initialized `value`,
        // and `&mut self` guarantees exclusive access.
        unsafe {
            let slot = self.slots.as_ptr().add(index as usize);
            Some(&mut (*slot).data.value)
        }
    }

    /// Returns the virtual address of slot `index` for cache-line alignment verification.
    #[inline]
    #[must_use]
    pub fn slot_addr(&self, index: SlabIndex) -> Option<usize> {
        if index >= self.capacity {
            return None;
        }
        // SAFETY: `index < self.capacity`.
        unsafe { Some(self.slots.as_ptr().add(index as usize) as
usize) }
    }

    /// Returns a read-only byte view of a free slot's raw memory for deterministic zeroing audits.
    /// Returns `None` if `index` is out of bounds or currently occupied.
    #[inline]
    #[must_use]
    pub fn inspect_free_slot_bytes(&self, index: SlabIndex) ->
Option<&[u8]> {
        if index >= self.capacity || self.is_occupied(index) {
            return None;
        }
        // SAFETY: Slot is free, zeroed except for `next_free: u32`, and lives for `&self`.
        unsafe {
            let ptr = self.slots.as_ptr().add(index as
usize).cast::<u8>();
            Some(core::slice::from_raw_parts(ptr,
size_of::<SlabSlot<T>>()))
        }
    }
}

impl<'arena, T> Drop for SlabAllocator<'arena, T> {
    fn drop(&mut self) {
        if self.len == 0 {
             return;
        }

        for word_idx in 0..self.bitset_words {
             // SAFETY: `word_idx < self.bitset_words`.
             let mut word = unsafe {
                 let p = self.occupied.as_ptr().add(word_idx);
                 let w = *p;
                 *p = 0;
                 w
             };
             while word != 0 {
                 let tz = word.trailing_zeros() as usize;
                 let slot_idx = (word_idx << 6) + tz;
                 // SAFETY: Every set bit corresponds to an initialized occupied slot `< self.capacity`.
                 unsafe {
                     let slot = self.slots.as_ptr().add(slot_idx);
                     if needs_drop::<T>() {
                          ManuallyDrop::drop(&mut (*slot).data.value);
                     }
                     ptr::write_bytes(slot, 0, 1);
                 }
                 word &= word - 1;
             }
        }
        self.len = 0;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ArenaConfig;
    use core::sync::atomic::{AtomicUsize, Ordering};

    #[repr(C)]
    #[derive(Copy, Clone, Debug, PartialEq, Eq)]
    struct TestOrder {
        order_id: u64,
        price: i64,
        qty: i64,
        flags: u64,
    }

    #[test]
    fn slab_alignment_zero_on_release_and_double_free_guards() {
        let arena = ArenaMemory::new(ArenaConfig::new(64 *
1024)).expect("arena");
        let mut slab: SlabAllocator<'_, TestOrder> =
             SlabAllocator::new_in(&arena, 128).expect("slab");

        assert_eq!(size_of::<SlabSlot<TestOrder>>(), 64);
        assert_eq!(align_of::<SlabSlot<TestOrder>>(), 64);

        for i in 0..128 {
             let addr = slab.slot_addr(i).unwrap();
             assert_eq!(addr % 64, 0, "slot {i} is not 64-byte
aligned");
        }

        let idx = slab
             .alloc(TestOrder {
                 order_id: u64::MAX,
                 price: -1,
                 qty: -1,
                 flags: u64::MAX,
             })
             .expect("alloc");
        assert_eq!(idx, 0);
        assert_eq!(slab.len(), 1);
        assert!(slab.is_occupied(idx));

        slab.free(idx).expect("free");
        assert_eq!(slab.len(), 0);
        assert!(!slab.is_occupied(idx));
        assert_eq!(slab.free(idx), Err(MemError::DoubleFree(idx)));
        assert_eq!(slab.free(999), Err(MemError::InvalidIndex(999)));

        // Verify bytes [4..64] after the 4-byte intrusive next_free handle are strictly zeroed.
        let raw = slab.inspect_free_slot_bytes(idx).expect("free slot
bytes");
        assert_eq!(raw.len(), 64);
        assert!(
             raw[4..].iter().all(|&b| b == 0),
             "released slot retained non-zero payload bytes"
        );
    }

    #[test]
    fn slab_exhaustion_and_drop_semantics() {
        static DROPS: AtomicUsize = AtomicUsize::new(0);

        struct Tracked(u64);
        impl Drop for Tracked {
                fn drop(&mut self) {
                    DROPS.fetch_add(1, Ordering::Relaxed);
                }
          }

        let arena = ArenaMemory::new(ArenaConfig::new(16 *
1024)).expect("arena");
        {
            let mut slab = SlabAllocator::new_in(&arena,
4).expect("slab");
            let a = slab.alloc(Tracked(1)).unwrap();
            let b = slab.alloc(Tracked(2)).unwrap();
            let _c = slab.alloc(Tracked(3)).unwrap();
            let _d = slab.alloc(Tracked(4)).unwrap();

            assert!(slab.is_full());
            assert_eq!(slab.alloc(Tracked(5)),
Err(MemError::SlabExhausted));

            slab.free(a).unwrap();
            // The rejected value is dropped by the failed allocation, then `a` is dropped by `free`.
            assert_eq!(DROPS.load(Ordering::Relaxed), 2);

            let reused = slab.alloc(Tracked(99)).unwrap();
            assert_eq!(reused, a);
            assert_eq!(slab.get(b).unwrap().0, 2);
        }
        // Remaining 4 live objects dropped cleanly on SlabAllocator::drop.
        assert_eq!(DROPS.load(Ordering::Relaxed), 6);
    }
}
