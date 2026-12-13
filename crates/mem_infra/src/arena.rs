use crate::{MemError, CACHE_LINE_SIZE};
use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::ptr::{self, NonNull};

#[cfg(target_os = "linux")]
const HUGE_PAGE_2MB: usize = 2 * 1024 * 1024;
#[cfg(target_os = "linux")]
const HUGE_PAGE_1GB: usize = 1024 * 1024 * 1024;

/// Explicit hugepage size requested for an arena mapping.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub enum HugePageSize {
    #[default]
    TwoMiB,
    OneGiB,
}

struct AssertCacheAligned<const ALIGN: usize>;
impl<const ALIGN: usize> AssertCacheAligned<ALIGN> {
    const VALID: () = {
        assert!(
            ALIGN >= CACHE_LINE_SIZE,
            "ArenaMemory alignment must be at least 64 bytes"
        );
        assert!(
            ALIGN.is_power_of_two(),
            "ArenaMemory alignment must be a power of two"
        );
    };
}

struct AssertTypedLayout<T, const ALIGN: usize>(PhantomData<T>);
impl<T, const ALIGN: usize> AssertTypedLayout<T, ALIGN> {
    const VALID: () = {
        assert!(
            ALIGN >= CACHE_LINE_SIZE,
            "ArenaMemory typed alignment must be at least 64 bytes"
        );
        assert!(
            ALIGN.is_power_of_two(),
            "ArenaMemory typed alignment must be a power of two"
        );
        assert!(
            ALIGN >= align_of::<T>(),
            "ArenaMemory alignment must satisfy align_of::<T>()"
        );
    };
}

#[inline]
const fn align_up(value: usize, align: usize) -> Option<usize> {
    match value.checked_add(align - 1) {
        Some(v) => Some(v & !(align - 1)),
        None => None,
    }
}

/// Configuration for `ArenaMemory` initialization.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ArenaConfig {
    /// Minimum usable byte capacity (rounded up to a 64-byte multiple).
    pub capacity_bytes: usize,
    /// Attempt `MAP_HUGETLB` (2 MiB pages on Linux) before falling back to regular pages.
    pub try_huge_pages: bool,
    /// Hugepage size used for the explicit `MAP_HUGETLB` attempt.
    pub huge_page_size: HugePageSize,
    /// Pre-fault and zero every mapped page during `Init` to eliminate hot-path minor faults.
    pub prefault: bool,
    /// Optionally pin the initializing thread to one logical CPU on Linux.
    pub cpu_core: Option<usize>,
}

impl ArenaConfig {
    #[must_use]
    pub const fn new(capacity_bytes: usize) -> Self {
        Self {
            capacity_bytes,
            try_huge_pages: true,
            huge_page_size: HugePageSize::TwoMiB,
            prefault: true,
            cpu_core: None,
        }
    }
}

/// Contiguous `mmap`-backed bump arena aligned to 64-byte cache lines.
pub struct ArenaMemory {
    base: NonNull<u8>,
    usable_capacity: usize,
    mapped_len: usize,
    offset: Cell<usize>,
    used_huge_pages: bool,
}

impl ArenaMemory {
    /// Pre-allocates the arena buffer from the OS. Must be called during `SimPhase::Init`.
    pub fn new(config: ArenaConfig) -> Result<Self, MemError> {
        if config.capacity_bytes == 0 {
            return Err(MemError::ZeroCapacity);
        }

        let usable_capacity =
            align_up(config.capacity_bytes, CACHE_LINE_SIZE).ok_or(MemError::ArithmeticOverflow)?;

        if let Some(core_id) = config.cpu_core {
            pin_current_thread(core_id)?;
        }

        let (base, mapped_len, used_huge_pages) = Self::os_map(
            usable_capacity,
            config.try_huge_pages,
            config.huge_page_size,
        )?;

        debug_assert_eq!(base.as_ptr() as usize % CACHE_LINE_SIZE, 0);

        if config.prefault {
            // SAFETY: `base` points to `mapped_len` writable bytes exclusively owned by this arena.
            unsafe {
                ptr::write_bytes(base.as_ptr(), 0, mapped_len);
            }
        }

        Ok(Self {
            base,
            usable_capacity,
            mapped_len,
            offset: Cell::new(0),
            used_huge_pages,
        })
    }

    #[cfg(unix)]
    fn os_map(
        usable_capacity: usize,
        try_huge_pages: bool,
        huge_page_size: HugePageSize,
    ) -> Result<(NonNull<u8>, usize, bool), MemError> {
        // SAFETY: `sysconf(_SC_PAGESIZE)` is a read-only POSIX query.
        let raw_page = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        let page_size = if raw_page > 0 {
            raw_page as usize
        } else {
            4096
        };

        #[cfg(target_os = "linux")]
        if try_huge_pages {
            let (page_len, huge_flag) = match huge_page_size {
                HugePageSize::TwoMiB => (HUGE_PAGE_2MB, 21u32 << 26),
                HugePageSize::OneGiB => (HUGE_PAGE_1GB, 30u32 << 26),
            };
            if let Some(huge_len) = align_up(usable_capacity, page_len) {
                // SAFETY: Anonymous private mapping with null address hint; checked against MAP_FAILED.
                let ptr = unsafe {
                    libc::mmap(
                        ptr::null_mut(),
                        huge_len,
                        libc::PROT_READ | libc::PROT_WRITE,
                        libc::MAP_PRIVATE
                            | libc::MAP_ANONYMOUS
                            | libc::MAP_HUGETLB
                            | huge_flag as i32,
                        -1,
                        0,
                    )
                };
                if ptr != libc::MAP_FAILED {
                    if let Some(nn) = NonNull::new(ptr.cast::<u8>()) {
                        return Ok((nn, huge_len, true));
                    }
                }
            }
        }

        #[cfg(not(target_os = "linux"))]
        let _ = (try_huge_pages, huge_page_size);

        let mapped_len =
            align_up(usable_capacity, page_size).ok_or(MemError::ArithmeticOverflow)?;

        // SAFETY: Anonymous private mapping with null address hint; checked against MAP_FAILED.
        let ptr = unsafe {
            libc::mmap(
                ptr::null_mut(),
                mapped_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };

        if ptr == libc::MAP_FAILED {
            let err = std::io::Error::last_os_error().raw_os_error().unwrap_or(-1);
            return Err(MemError::OsMappingFailed(err));
        }

        #[cfg(target_os = "linux")]
        if try_huge_pages {
            // Best-effort transparent huge-page hint when explicit MAP_HUGETLB is unavailable.
            // SAFETY: `ptr` is a valid mapping of `mapped_len` bytes.
            unsafe {
                let _ = libc::madvise(ptr, mapped_len, libc::MADV_HUGEPAGE);
            }
        }

        let base = NonNull::new(ptr.cast::<u8>()).ok_or(MemError::OsMappingFailed(-1))?;
        Ok((base, mapped_len, false))
    }

    #[cfg(not(unix))]
    fn os_map(
        usable_capacity: usize,
        _try_huge_pages: bool,
        _huge_page_size: HugePageSize,
    ) -> Result<(NonNull<u8>, usize, bool), MemError> {
        use std::alloc::{alloc_zeroed, Layout};

        let mapped_len = align_up(usable_capacity, 4096).ok_or(MemError::ArithmeticOverflow)?;
        let layout =
            Layout::from_size_align(mapped_len, 4096).map_err(|_| MemError::ArithmeticOverflow)?;
        // SAFETY: `layout` has non-zero size and power-of-two alignment.
        let ptr = unsafe { alloc_zeroed(layout) };
        let base = NonNull::new(ptr).ok_or(MemError::OsMappingFailed(-1))?;
        Ok((base, mapped_len, false))
    }

    /// Logical usable capacity in bytes (identical across hosts regardless of page size).
    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        self.usable_capacity
    }

    /// Total OS-mapped size in bytes (page- or hugepage-rounded).
    #[inline]
    #[must_use]
    pub const fn mapped_len(&self) -> usize {
        self.mapped_len
    }

    /// Current bump cursor offset in bytes.
    #[inline]
    #[must_use]
    pub fn used(&self) -> usize {
        self.offset.get()
    }

    /// Remaining unallocated bytes inside `usable_capacity`.
    #[inline]
    #[must_use]
    pub fn remaining(&self) -> usize {
        self.usable_capacity.saturating_sub(self.offset.get())
    }

    /// Returns `true` if explicit OS huge pages (`MAP_HUGETLB`) backed this arena.
    #[inline]
    #[must_use]
    pub const fn used_huge_pages(&self) -> bool {
        self.used_huge_pages
    }

    /// Base virtual address of the arena.
    #[inline]
    #[must_use]
    pub fn base_addr(&self) -> usize {
        self.base.as_ptr() as usize
    }

    /// Bump-allocates `byte_len` bytes aligned to compile-time `ALIGN` (>= 64, power of two).
    #[inline]
    pub fn alloc_raw<const ALIGN: usize>(&self, byte_len: usize) -> Result<NonNull<u8>, MemError> {
        let () = AssertCacheAligned::<ALIGN>::VALID;

        let current = self.offset.get();
        let aligned = align_up(current, ALIGN).ok_or(MemError::ArithmeticOverflow)?;
        let end = aligned
            .checked_add(byte_len)
            .ok_or(MemError::ArithmeticOverflow)?;

        if end > self.usable_capacity {
            return Err(MemError::ArenaExhausted {
                requested: byte_len,
                remaining: self.usable_capacity.saturating_sub(aligned),
            });
        }

        self.offset.set(end);
        // SAFETY: `aligned <= end <= self.usable_capacity <= self.mapped_len`, and `self.base` is non-null.
        let ptr = unsafe { NonNull::new_unchecked(self.base.as_ptr().add(aligned)) };
        debug_assert_eq!(ptr.as_ptr() as usize % ALIGN, 0);
        Ok(ptr)
    }

    /// Bump-allocates and deterministically zero-initializes `count` elements of `T`
    /// aligned to compile-time `ALIGN` (>= 64 and >= `align_of::<T>()`).
    #[inline]
    pub fn alloc_zeroed_array<T, const ALIGN: usize>(
        &self,
        count: usize,
    ) -> Result<NonNull<T>, MemError> {
        let () = AssertTypedLayout::<T, ALIGN>::VALID;

        let byte_len = count
            .checked_mul(size_of::<T>())
            .ok_or(MemError::ArithmeticOverflow)?;

        let raw = self.alloc_raw::<ALIGN>(byte_len)?;
        if byte_len > 0 {
            // SAFETY: `raw` points to a freshly carved, exclusively owned region of `byte_len` bytes.
            unsafe {
                ptr::write_bytes(raw.as_ptr(), 0, byte_len);
            }
        }
        Ok(raw.cast::<T>())
    }

    /// Resets the bump cursor to zero. Requires `&mut self`, statically guaranteeing no
    /// borrowed `SlabAllocator` or slice remains alive.
    #[inline]
    pub fn reset(&mut self) {
        self.offset.set(0);
    }
}

/// Pins the current thread to one logical CPU where the host supports Linux affinity APIs.
pub fn pin_current_thread(core_id: usize) -> Result<(), MemError> {
    #[cfg(target_os = "linux")]
    {
        let mut set = unsafe { core::mem::zeroed::<libc::cpu_set_t>() };
        unsafe { libc::CPU_ZERO(&mut set) };
        unsafe { libc::CPU_SET(core_id, &mut set) };
        let rc = unsafe { libc::sched_setaffinity(0, core::mem::size_of_val(&set), &set) };
        if rc != 0 {
            return Err(MemError::OsMappingFailed(
                std::io::Error::last_os_error().raw_os_error().unwrap_or(-1),
            ));
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = core_id;
        Err(MemError::OsMappingFailed(-1))
    }
}

impl Drop for ArenaMemory {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            // SAFETY: `self.base` and `self.mapped_len` were produced by `libc::mmap` in `os_map`.
            unsafe {
                let _ = libc::munmap(self.base.as_ptr().cast(), self.mapped_len);
            }
        }

        #[cfg(not(unix))]
        {
            use std::alloc::{dealloc, Layout};
            if let Ok(layout) = Layout::from_size_align(self.mapped_len, 4096) {
                // SAFETY: `self.base` was allocated with the exact same `layout` in `os_map`.
                unsafe {
                    dealloc(self.base.as_ptr(), layout);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arena_bump_alignment_and_reset() {
        let mut arena = ArenaMemory::new(ArenaConfig::new(8192)).expect("arena creation");
        assert_eq!(arena.base_addr() % CACHE_LINE_SIZE, 0);
        assert_eq!(arena.capacity(), 8192);

        let p1 = arena.alloc_raw::<64>(13).expect("alloc 64");
        let p2 = arena.alloc_raw::<128>(32).expect("alloc 128");
        let p3 = arena.alloc_raw::<4096>(64).expect("alloc 4096");

        assert_eq!(p1.as_ptr() as usize % 64, 0);
        assert_eq!(p2.as_ptr() as usize % 128, 0);
        assert_eq!(p3.as_ptr() as usize % 4096, 0);
        assert!(p2.as_ptr() as usize >= p1.as_ptr() as usize + 13);
        assert!(p3.as_ptr() as usize >= p2.as_ptr() as usize + 32);

        assert!(matches!(
            arena.alloc_raw::<64>(8192),
            Err(MemError::ArenaExhausted { .. })
        ));

        arena.reset();
        assert_eq!(arena.used(), 0);
        assert_eq!(arena.remaining(), 8192);
    }
}
