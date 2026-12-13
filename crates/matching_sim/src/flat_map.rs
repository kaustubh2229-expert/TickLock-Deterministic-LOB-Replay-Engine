use core::marker::PhantomData;
use core::mem::size_of;
use core::ptr::NonNull;
use mem_infra::{ArenaMemory, MemError, CACHE_LINE_SIZE};
#[repr(C)]
#[derive(Copy, Clone, Debug, Default)]
struct Entry<V: Copy + Default> {
    key: u64,
    value: V,
    /// `0` = empty slot; `>= 1` = occupied with probe sequence length `psl - 1`.
    psl: u32,
}

#[inline(always)]
const fn hash_u64(key: u64) -> usize {
    let mut x = key.wrapping_mul(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (x ^ (x >> 31)) as usize
}

/// Fixed-capacity Robin Hood hash map carved from `ArenaMemory` with backward-shift deletion.
pub struct FlatU64Map<'arena, V: Copy + Default> {
    slots: NonNull<Entry<V>>,
    mask: usize,
    len: usize,
    max_load: usize,
    _marker: PhantomData<&'arena mut [Entry<V>]>,
}

#[derive(Copy, Clone, Debug, Eq, PartialEq)]
pub enum FlatMapInsertError {
    Capacity,
}

// SAFETY: Exclusively owns its arena slice for `'arena`. unsafe impl<V: Copy + Default + Send> Send for FlatU64Map<'_, V> {}

impl<'arena, V: Copy + Default> FlatU64Map<'arena, V> {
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
        Self::table_capacity_for(max_entries) * size_of::<Entry<V>>()
    }

    pub fn new_in(arena: &'arena ArenaMemory, max_entries: usize) -> Result<Self, MemError> {
        if max_entries == 0 {
            return Err(MemError::ZeroCapacity);
        }
        let capacity = Self::table_capacity_for(max_entries);
        let slots = arena.alloc_zeroed_array::<Entry<V>, CACHE_LINE_SIZE>(capacity)?;
        Ok(Self {
            slots,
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
    pub fn get(&self, key: u64) -> Option<V> {
        let mut idx = hash_u64(key) & self.mask;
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

    /// Inserts `(key, value)` if absent. Returns `Ok(true)` on insert, `Ok(false)` on duplicate,
    /// or `Err(FlatMapInsertError::Capacity)` if `max_load` is reached.
    #[inline]
    pub fn insert(&mut self, key: u64, value: V) -> Result<bool, FlatMapInsertError> {
        if self.len >= self.max_load {
            return Err(FlatMapInsertError::Capacity);
        }

        let mut idx = hash_u64(key) & self.mask;
        let mut incoming = Entry { key, value, psl: 1 };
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

    /// Removes `key` with backward-shift deletion (zero tombstones).
    #[inline]
    pub fn remove(&mut self, key: u64) -> Option<V> {
        let mut idx = hash_u64(key) & self.mask;
        let mut psl = 1u32;

        loop {
            // SAFETY: `idx <= self.mask < self.capacity`.
            let slot = unsafe { *self.slots.as_ptr().add(idx) };
            if slot.psl == 0 || psl > slot.psl {
                return None;
            }
            if slot.key == key {
                let removed = slot.value;
                loop {
                    let next_idx = (idx + 1) & self.mask;
                    // SAFETY: Both `idx` and `next_idx` are `< self.capacity`.
                    unsafe {
                        let next_slot = *self.slots.as_ptr().add(next_idx);
                        if next_slot.psl <= 1 {
                            *self.slots.as_ptr().add(idx) = Entry::default();
                            break;
                        }
                        *self.slots.as_ptr().add(idx) = Entry {
                            key: next_slot.key,
                            value: next_slot.value,
                            psl: next_slot.psl - 1,
                        };
                    }
                    idx = next_idx;
                }
                self.len -= 1;
                return Some(removed);
            }
            idx = (idx + 1) & self.mask;
            psl += 1;
        }
    }
}
