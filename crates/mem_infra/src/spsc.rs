#[cfg(not(feature = "loom"))]
use crate::CACHE_LINE_SIZE;
use core::cell::Cell;
use core::marker::PhantomData;
use core::mem::{needs_drop, MaybeUninit};
use core::ptr::{self, NonNull};

use crate::{ArenaMemory, MemError};

#[cfg(not(feature = "loom"))]
mod sync {
    pub use core::sync::atomic::{AtomicUsize, Ordering};
    pub use std::sync::Arc;

    #[repr(transparent)]
    pub struct CellBox<T>(core::cell::UnsafeCell<T>);

    impl<T> CellBox<T> {
        #[inline]
        pub const fn new(value: T) -> Self {
            Self(core::cell::UnsafeCell::new(value))
        }

        #[inline(always)]
        pub unsafe fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
            f(self.0.get())
        }

        #[inline(always)]
        pub unsafe fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
            f(self.0.get())
        }
    }
}

#[cfg(feature = "loom")]
mod sync {
    pub use loom::sync::atomic::{AtomicUsize, Ordering};
    pub use loom::sync::Arc;

    pub struct CellBox<T>(loom::cell::UnsafeCell<T>);

    impl<T> CellBox<T> {
        #[inline]
        pub fn new(value: T) -> Self {
            Self(loom::cell::UnsafeCell::new(value))
        }

        #[inline(always)]
        pub unsafe fn with<R>(&self, f: impl FnOnce(*const T) -> R) -> R {
            self.0.with(f)
        }

        #[inline(always)]
        pub unsafe fn with_mut<R>(&self, f: impl FnOnce(*mut T) -> R) -> R {
            self.0.with_mut(f)
        }
    }
}

use sync::{Arc, AtomicUsize, CellBox, Ordering};

/// Producer-owned cache line (bytes 0..64).
#[repr(C, align(64))]
struct ProducerCursor {
    /// Published monotonic write sequence (Release store by producer, Acquire load by consumer).
    head: AtomicUsize,
    /// Producer-private mirror of `head` avoiding redundant atomic loads.
    local_head: CellBox<usize>,
    /// Producer-private cached snapshot of consumer `tail`.
    cached_tail: CellBox<usize>,
}

impl ProducerCursor {
    #[inline]
    fn new() -> Self {
        Self {
            head: AtomicUsize::new(0),
            local_head: CellBox::new(0),
            cached_tail: CellBox::new(0),
        }
    }
}

/// Consumer-owned cache line (bytes 64..128).
#[repr(C, align(64))]
struct ConsumerCursor {
    /// Published monotonic read sequence (Release store by consumer, Acquire load by producer).
    tail: AtomicUsize,
    /// Consumer-private mirror of `tail` avoiding redundant atomic loads.
    local_tail: CellBox<usize>,
    /// Consumer-private cached snapshot of producer `head`.
    cached_head: CellBox<usize>,
}

impl ConsumerCursor {
    #[inline]
    fn new() -> Self {
        Self {
            tail: AtomicUsize::new(0),
            local_tail: CellBox::new(0),
            cached_head: CellBox::new(0),
        }
    }
}

#[cfg(not(feature = "loom"))]
#[repr(C, align(64))]
struct AlignedSlots<T, const N: usize> {
    slots: core::cell::UnsafeCell<[MaybeUninit<T>; N]>,
}

#[cfg(feature = "loom")]
#[repr(C, align(64))]
struct AlignedSlots<T, const N: usize> {
    slots: [CellBox<MaybeUninit<T>>; N],
}

impl<T, const N: usize> AlignedSlots<T, N> {
    #[inline]
    fn new_uninit() -> Self {
        #[cfg(not(feature = "loom"))]
        {
            Self {
                slots: core::cell::UnsafeCell::new(core::array::from_fn(|_| MaybeUninit::uninit())),
            }
        }
        #[cfg(feature = "loom")]
        {
            Self {
                slots: core::array::from_fn(|_| CellBox::new(MaybeUninit::uninit())),
            }
        }
    }

    #[inline(always)]
    unsafe fn write_slot(&self, index: usize, value: T) {
        #[cfg(not(feature = "loom"))]
        {
            // SAFETY: Caller guarantees exclusive producer ownership of `index < N`.
            unsafe {
                let ptr = self.slots.get().cast::<MaybeUninit<T>>().add(index);
                (*ptr).write(value);
            }
        }
        #[cfg(feature = "loom")]
        {
            // SAFETY: Caller guarantees exclusive producer ownership of `index < N`.
            unsafe {
                self.slots[index].with_mut(|slot| {
                    (*slot).write(value);
                });
            }
        }
    }

    #[inline(always)]
    unsafe fn read_slot(&self, index: usize) -> T {
        #[cfg(not(feature = "loom"))]
        {
            // SAFETY: Caller guarantees `index < N` was initialized and synchronized via Acquire.
            unsafe {
                let ptr = self.slots.get().cast::<MaybeUninit<T>>().add(index);
                (*ptr).assume_init_read()
            }
        }
        #[cfg(feature = "loom")]
        {
            // SAFETY: Caller guarantees `index < N` was initialized and synchronized via Acquire.
            unsafe { self.slots[index].with(|slot| (*slot).assume_init_read()) }
        }
    }

    #[inline(always)]
    unsafe fn drop_slot(&self, index: usize) {
        #[cfg(not(feature = "loom"))]
        {
            // SAFETY: Exclusive drop access; caller guarantees `index < N` is initialized.
            unsafe {
                let ptr = self.slots.get().cast::<MaybeUninit<T>>().add(index);
                (*ptr).assume_init_drop();
            }
        }
        #[cfg(feature = "loom")]
        {
            // SAFETY: Exclusive drop access; caller guarantees `index < N` is initialized.
            unsafe {
                self.slots[index].with_mut(|slot| {
                    (*slot).assume_init_drop();
                });
            }
        }
    }

    #[inline(always)]
    unsafe fn write_batch_copy(&self, start_idx: usize, src: &[T])
    where
        T: Copy,
    {
        let count = src.len();
        debug_assert!(count <= N);

        #[cfg(not(feature = "loom"))]
        {
            let first = (N - start_idx).min(count);
            let second = count - first;
            // SAFETY:
            // - Caller guarantees all `count` slots starting at `start_idx` (mod N) are free and
            //   exclusively owned by the producer.
            // - `self.slots.get()` has provenance over the entire `[MaybeUninit<T>; N]` array.
            // - `MaybeUninit<T>` has identical size and alignment to `T`.
            unsafe {
                let base = self.slots.get().cast::<T>();
                ptr::copy_nonoverlapping(src.as_ptr(), base.add(start_idx), first);
                if second > 0 {
                    ptr::copy_nonoverlapping(src.as_ptr().add(first), base, second);
                }
            }
        }

        #[cfg(feature = "loom")]
        {
            let mask = N - 1;
            for (k, &item) in src.iter().enumerate() {
                // SAFETY: Each slot `(start_idx + k) & mask` is exclusively owned by producer.
                unsafe {
                    self.write_slot((start_idx + k) & mask, item);
                }
            }
        }
    }

    #[inline(always)]
    unsafe fn read_batch_copy(&self, start_idx: usize, dst: &mut [T])
    where
        T: Copy,
    {
        let count = dst.len();
        debug_assert!(count <= N);

        #[cfg(not(feature = "loom"))]
        {
            let first = (N - start_idx).min(count);
            let second = count - first;
            // SAFETY:
            // - Caller guarantees all `count` slots starting at `start_idx` (mod N) were
            //    initialized by the producer and synchronized via Acquire.
            // - `self.slots.get()` has provenance over the entire `[MaybeUninit<T>; N]` array.
            unsafe {
                let base = self.slots.get().cast::<T>();
                ptr::copy_nonoverlapping(base.add(start_idx), dst.as_mut_ptr(), first);
                if second > 0 {
                    ptr::copy_nonoverlapping(base, dst.as_mut_ptr().add(first), second);
                }
            }
        }

        #[cfg(feature = "loom")]
        {
            let mask = N - 1;
            for (k, out) in dst.iter_mut().enumerate() {
                // SAFETY: Each slot `(start_idx + k) & mask` is synchronized via Acquire.
                unsafe {
                    *out = self.read_slot((start_idx + k) & mask);
                }
            }
        }
    }
}

#[cfg(not(feature = "loom"))]
const _: () = {
    use core::mem::{align_of, size_of};
    assert!(size_of::<ProducerCursor>() == CACHE_LINE_SIZE);
    assert!(align_of::<ProducerCursor>() == CACHE_LINE_SIZE);
    assert!(size_of::<ConsumerCursor>() == CACHE_LINE_SIZE);
    assert!(align_of::<ConsumerCursor>() == CACHE_LINE_SIZE);
};

/// LMAX Disruptor-style, cache-line-padded lock-free SPSC ring buffer.
///
/// Capacity `N` is enforced to be a power of two at compile time.
#[repr(C, align(64))]
pub struct SpscRingBuffer<T, const N: usize> {
    producer: ProducerCursor,
    consumer: ConsumerCursor,
    ring: AlignedSlots<T, N>,
}

// SAFETY: The ring's only cross-thread mutation is through the producer/consumer endpoints,
// whose atomic cursors and unique endpoint types enforce the SPSC ownership invariant.
unsafe impl<T: Send, const N: usize> Send for SpscRingBuffer<T, N> {}
// SAFETY: Shared access to the backing ring is safe because producer and consumer slots are
// disjoint and synchronized by the acquire/release cursors; no direct mutable API is exposed on
// `&SpscRingBuffer`.
unsafe impl<T: Send, const N: usize> Sync for SpscRingBuffer<T, N> {}

impl<T, const N: usize> SpscRingBuffer<T, N> {
    const ASSERT_POWER_OF_TWO: () = {
        assert!(
            N.is_power_of_two(),
            "SpscRingBuffer capacity N must be a non-zero power of
two"
        );
        assert!(
            N <= (usize::MAX >> 1) + 1,
            "SpscRingBuffer capacity N exceeds half the address space"
        );
    };

    const MASK: usize = N - 1;

    /// Constructs a ring buffer on the stack or inside a container (best for small/medium `N` or Loom).
    #[must_use]
    pub fn new() -> Self {
        let () = Self::ASSERT_POWER_OF_TWO;
        Self {
            producer: ProducerCursor::new(),
            consumer: ConsumerCursor::new(),
            ring: AlignedSlots::new_uninit(),
        }
    }

    /// Zero-heap, in-place construction inside `ArenaMemory` (avoids stack overflow for large `N`).
    #[cfg(not(feature = "loom"))]
    pub fn new_in<'arena>(arena: &'arena ArenaMemory) -> Result<&'arena mut Self, MemError> {
        let () = Self::ASSERT_POWER_OF_TWO;

        let raw = arena.alloc_zeroed_array::<MaybeUninit<Self>, CACHE_LINE_SIZE>(1)?;
        let base = raw.as_ptr().cast::<Self>();

        // SAFETY:
        // - `base` is 64-byte aligned, exclusively owned for `'arena`, and zero-initialized.
        // - Explicitly initializing `producer` and `consumer` avoids relying on atomic zero-bit layout.
        // - `ring` holds `MaybeUninit<T>` elements, which are valid in their zeroed state.
        unsafe {
            ptr::addr_of_mut!((*base).producer).write(ProducerCursor::new());

            ptr::addr_of_mut!((*base).consumer).write(ConsumerCursor::new());
            Ok(&mut *base)
        }
    }

    /// Loom uses its own atomic and cell implementations, so arena placement is not available in
    /// model-checking builds. This compatibility constructor keeps dependent crates buildable;
    /// production builds always use the arena-backed implementation above.
    #[cfg(feature = "loom")]
    pub fn new_in<'arena>(_arena: &'arena ArenaMemory) -> Result<&'arena mut Self, MemError> {
        Ok(Box::leak(Box::new(Self::new())))
    }

    /// Splits a mutable reference into a unique `(SpscProducer, SpscConsumer)` pair.
    /// Ideal for zero-allocation `std::thread::scope` pipelines backed by `ArenaMemory`.
    #[inline]
    #[must_use]
    pub fn split(&mut self) -> (SpscProducer<'_, T, N>, SpscConsumer<'_, T, N>) {
        let () = Self::ASSERT_POWER_OF_TWO;
        let ptr = NonNull::from(self);
        (
            SpscProducer {
                rb: ptr,
                _marker: PhantomData,
            },
            SpscConsumer {
                rb: ptr,
                _marker: PhantomData,
            },
        )
    }

    /// Consumes the ring buffer into `'static` `Arc`-backed `(OwnedProducer, OwnedConsumer)` handles.
    #[inline]
    #[must_use]
    pub fn split_owned(self) -> (OwnedProducer<T, N>, OwnedConsumer<T, N>) {
        let () = Self::ASSERT_POWER_OF_TWO;
        let shared = Arc::new(self);
        (
            OwnedProducer {
                rb: Arc::clone(&shared),
                _not_sync: PhantomData,
            },
            OwnedConsumer {
                rb: shared,
                _not_sync: PhantomData,
            },
        )
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Approximate number of elements currently buffered.
    #[inline]
    #[must_use]
    pub fn len(&self) -> usize {
        let head = self.producer.head.load(Ordering::Acquire);
        let tail = self.consumer.tail.load(Ordering::Acquire);
        head.wrapping_sub(tail)
    }

    #[inline]
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[inline]
    #[must_use]
    pub fn is_full(&self) -> bool {
        self.len() == N
    }

    /// Drops any buffered elements and resets all cursors and shadow caches to zero.
    pub fn reset(&mut self) {
        self.drain_remaining_for_drop();
        self.producer.head.store(0, Ordering::Release);
        self.consumer.tail.store(0, Ordering::Release);
        // SAFETY: Exclusive `&mut self` guarantees no producer or consumer handle exists.
        unsafe {
            self.producer.local_head.with_mut(|p| *p = 0);
            self.producer.cached_tail.with_mut(|p| *p = 0);
            self.consumer.local_tail.with_mut(|p| *p = 0);
            self.consumer.cached_head.with_mut(|p| *p = 0);
        }
    }

    /// Exposes internal field byte addresses for cache-line separation verification.
    #[inline]
    #[must_use]
    pub fn cache_line_addresses(&self) -> (usize, usize, usize) {
        (
            ptr::addr_of!(self.producer) as usize,
            ptr::addr_of!(self.consumer) as usize,
            ptr::addr_of!(self.ring) as usize,
        )
    }

    fn drain_remaining_for_drop(&mut self) {
        if !needs_drop::<T>() {
            return;
        }
        let head = self.producer.head.load(Ordering::Acquire);
        let mut tail = self.consumer.tail.load(Ordering::Acquire);
        while tail != head {
            let idx = tail & Self::MASK;
            // SAFETY: Exclusive `&mut self`; slots in `[tail, head)` are initialized.
            unsafe {
                self.ring.drop_slot(idx);
            }
            tail = tail.wrapping_add(1);
        }
    }

    /// Internal single-producer push.
    ///
    /// SAFETY: Must only be invoked by the sole active producer handle.
    #[inline]
    unsafe fn push_one(&self, value: T) -> Result<(), T> {
        // SAFETY: Producer exclusively owns `local_head` and `cached_tail`.
        let head = unsafe { self.producer.local_head.with(|p| *p) };
        let mut cached_tail = unsafe { self.producer.cached_tail.with(|p| *p) };

        if head.wrapping_sub(cached_tail) == N {
            cached_tail = self.consumer.tail.load(Ordering::Acquire);
            // SAFETY: Producer exclusively owns `cached_tail`.
            unsafe {
                self.producer.cached_tail.with_mut(|p| *p = cached_tail);
            }
            if head.wrapping_sub(cached_tail) == N {
                return Err(value);
            }
        }

        // SAFETY: Slot `head & MASK` is free and synchronized via Acquire load of `tail`.
        unsafe {
            self.ring.write_slot(head & Self::MASK, value);
        }

        let next_head = head.wrapping_add(1);
        // SAFETY: Producer exclusively owns `local_head`.
        unsafe {
            self.producer.local_head.with_mut(|p| *p = next_head);
        }
        self.producer.head.store(next_head, Ordering::Release);
        Ok(())
    }

    /// Internal single-producer batch push (amortizes Release store across the full batch).
    ///
    /// SAFETY: Must only be invoked by the sole active producer handle.
    #[inline]
    unsafe fn push_batch(&self, src: &[T]) -> usize
    where
        T: Copy,
    {
        if src.is_empty() {
            return 0;
        }

        // SAFETY: Producer exclusively owns `local_head` and `cached_tail`.
        let head = unsafe { self.producer.local_head.with(|p| *p) };
        let cached_tail = unsafe { self.producer.cached_tail.with(|p| *p) };

        let mut avail = N - head.wrapping_sub(cached_tail);
        if avail < src.len() {
            let fresh_tail = self.consumer.tail.load(Ordering::Acquire);
            // SAFETY: Producer exclusively owns `cached_tail`.
            unsafe {
                self.producer.cached_tail.with_mut(|p| *p = fresh_tail);
            }
            avail = N - head.wrapping_sub(fresh_tail);
            if avail == 0 {
                return 0;
            }
        }

        let to_write = src.len().min(avail);
        // SAFETY: All `to_write` slots starting at `head & MASK` are free and synchronized.
        unsafe {
            self.ring
                .write_batch_copy(head & Self::MASK, &src[..to_write]);
        }

        let next_head = head.wrapping_add(to_write);
        // SAFETY: Producer exclusively owns `local_head`.
        unsafe {
            self.producer.local_head.with_mut(|p| *p = next_head);
        }
        self.producer.head.store(next_head, Ordering::Release);
        to_write
    }

    /// Internal single-consumer pop.
    ///
    /// SAFETY: Must only be invoked by the sole active consumer handle.
    #[inline]
    unsafe fn pop_one(&self) -> Option<T> {
        // SAFETY: Consumer exclusively owns `local_tail` and `cached_head`.
        let tail = unsafe { self.consumer.local_tail.with(|p| *p) };
        let mut cached_head = unsafe { self.consumer.cached_head.with(|p| *p) };

        if cached_head == tail {
            cached_head = self.producer.head.load(Ordering::Acquire);
            // SAFETY: Consumer exclusively owns `cached_head`.
            unsafe {
                self.consumer.cached_head.with_mut(|p| *p = cached_head);
            }
            if cached_head == tail {
                return None;
            }
        }

        // SAFETY: Slot `tail & MASK` was initialized and synchronized via Acquire load of `head`.
        let item = unsafe { self.ring.read_slot(tail & Self::MASK) };

        let next_tail = tail.wrapping_add(1);
        // SAFETY: Consumer exclusively owns `local_tail`.
        unsafe {
            self.consumer.local_tail.with_mut(|p| *p = next_tail);
        }
        self.consumer.tail.store(next_tail, Ordering::Release);
        Some(item)
    }

    /// Internal single-consumer batch pop (amortizes Release store across the full batch).
    ///
    /// SAFETY: Must only be invoked by the sole active consumer handle.
    #[inline]
    unsafe fn pop_batch(&self, dst: &mut [T]) -> usize
    where
        T: Copy,
    {
        if dst.is_empty() {
            return 0;
        }

        // SAFETY: Consumer exclusively owns `local_tail` and `cached_head`.
        let tail = unsafe { self.consumer.local_tail.with(|p| *p) };
        let cached_head = unsafe { self.consumer.cached_head.with(|p| *p) };

        let mut avail = cached_head.wrapping_sub(tail);
        if avail < dst.len() {
            let fresh_head = self.producer.head.load(Ordering::Acquire);
            // SAFETY: Consumer exclusively owns `cached_head`.
            unsafe {
                self.consumer.cached_head.with_mut(|p| *p = fresh_head);
            }
            avail = fresh_head.wrapping_sub(tail);
            if avail == 0 {
                return 0;
            }
        }

        let to_read = dst.len().min(avail);
        // SAFETY: All `to_read` slots starting at `tail & MASK` are initialized and synchronized.
        unsafe {
            self.ring
                .read_batch_copy(tail & Self::MASK, &mut dst[..to_read]);
        }

        let next_tail = tail.wrapping_add(to_read);
        // SAFETY: Consumer exclusively owns `local_tail`.
        unsafe {
            self.consumer.local_tail.with_mut(|p| *p = next_tail);
        }
        self.consumer.tail.store(next_tail, Ordering::Release);
        to_read
    }

    /// Internal single-consumer batch pop into uninitialized storage (works for non-`Copy` `T`).
    ///
    /// SAFETY: Must only be invoked by the sole active consumer handle.
    #[inline]
    unsafe fn pop_batch_uninit(&self, dst: &mut [MaybeUninit<T>]) -> usize {
        if dst.is_empty() {
            return 0;
        }

        // SAFETY: Consumer exclusively owns `local_tail` and `cached_head`.
        let tail = unsafe { self.consumer.local_tail.with(|p| *p) };
        let cached_head = unsafe { self.consumer.cached_head.with(|p| *p) };

        let mut avail = cached_head.wrapping_sub(tail);
        if avail < dst.len() {
            let fresh_head = self.producer.head.load(Ordering::Acquire);
            // SAFETY: Consumer exclusively owns `cached_head`.
            unsafe {
                self.consumer.cached_head.with_mut(|p| *p = fresh_head);
            }
            avail = fresh_head.wrapping_sub(tail);
            if avail == 0 {
                return 0;
            }
        }

        let to_read = dst.len().min(avail);
        for (k, out) in dst.iter_mut().take(to_read).enumerate() {
            // SAFETY: Each slot `(tail + k) & MASK` is initialized and synchronized via Acquire.
            let item = unsafe { self.ring.read_slot(tail.wrapping_add(k) & Self::MASK) };
            out.write(item);
        }

        let next_tail = tail.wrapping_add(to_read);
        // SAFETY: Consumer exclusively owns `local_tail`.
        unsafe {
            self.consumer.local_tail.with_mut(|p| *p = next_tail);
        }
        self.consumer.tail.store(next_tail, Ordering::Release);
        to_read
    }
}

impl<T, const N: usize> Default for SpscRingBuffer<T, N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<T, const N: usize> Drop for SpscRingBuffer<T, N> {
    fn drop(&mut self) {
        self.drain_remaining_for_drop();
    }
}

/// Borrowed single-producer endpoint (`Send + !Sync`).
pub struct SpscProducer<'a, T, const N: usize> {
    rb: NonNull<SpscRingBuffer<T, N>>,
    _marker: PhantomData<(&'a mut SpscRingBuffer<T, N>, Cell<()>)>,
}

// SAFETY: Producer owns exclusive rights to the producer cache line and transfers `T: Send` values.
unsafe impl<T: Send, const N: usize> Send for SpscProducer<'_, T, N> {}

impl<T, const N: usize> SpscProducer<'_, T, N> {
    #[inline]
    pub fn try_push(&mut self, value: T) -> Result<(), T> {
        // SAFETY: `rb` is valid for `'a` and `self` is the unique producer.
        unsafe { self.rb.as_ref().push_one(value) }
    }

    #[inline]
    pub fn try_push_batch(&mut self, src: &[T]) -> usize
    where
        T: Copy,
    {
        // SAFETY: `rb` is valid for `'a` and `self` is the unique producer.
        unsafe { self.rb.as_ref().push_batch(src) }
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        N
    }
}

/// Borrowed single-consumer endpoint (`Send + !Sync`).
pub struct SpscConsumer<'a, T, const N: usize> {
    rb: NonNull<SpscRingBuffer<T, N>>,
    _marker: PhantomData<(&'a mut SpscRingBuffer<T, N>, Cell<()>)>,
}

// SAFETY: Consumer owns exclusive rights to the consumer cache line and receives `T: Send` values.
unsafe impl<T: Send, const N: usize> Send for SpscConsumer<'_, T, N> {}

impl<T, const N: usize> SpscConsumer<'_, T, N> {
    #[inline]
    pub fn try_pop(&mut self) -> Option<T> {
        // SAFETY: `rb` is valid for `'a` and `self` is the unique consumer.
        unsafe { self.rb.as_ref().pop_one() }
    }

    #[inline]
    pub fn try_pop_batch(&mut self, dst: &mut [T]) -> usize
    where
        T: Copy,
    {
        // SAFETY: `rb` is valid for `'a` and `self` is the unique consumer.
        unsafe { self.rb.as_ref().pop_batch(dst) }
    }

    #[inline]
    pub fn try_pop_batch_uninit(&mut self, dst: &mut [MaybeUninit<T>]) -> usize {
        // SAFETY: `rb` is valid for `'a` and `self` is the unique consumer.
        unsafe { self.rb.as_ref().pop_batch_uninit(dst) }
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        N
    }
}

/// Owned (`Arc`-backed) single-producer endpoint (`Send + !Sync`) for `'static` threads and Loom.
pub struct OwnedProducer<T, const N: usize> {
    rb: Arc<SpscRingBuffer<T, N>>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `OwnedProducer` is the sole producer for the underlying `SpscRingBuffer`. unsafe impl<T: Send, const N: usize> Send for OwnedProducer<T, N> {}

impl<T, const N: usize> OwnedProducer<T, N> {
    #[inline]
    pub fn try_push(&mut self, value: T) -> Result<(), T> {
        // SAFETY: Sole producer handle created by `split_owned`.
        unsafe { self.rb.push_one(value) }
    }

    #[inline]
    pub fn try_push_batch(&mut self, src: &[T]) -> usize
    where
        T: Copy,
    {
        // SAFETY: Sole producer handle created by `split_owned`.
        unsafe { self.rb.push_batch(src) }
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        N
    }
}

/// Owned (`Arc`-backed) single-consumer endpoint (`Send + !Sync`) for `'static` threads and Loom.
pub struct OwnedConsumer<T, const N: usize> {
    rb: Arc<SpscRingBuffer<T, N>>,
    _not_sync: PhantomData<Cell<()>>,
}

// SAFETY: `OwnedConsumer` is the sole consumer for the underlying `SpscRingBuffer`. unsafe impl<T: Send, const N: usize> Send for OwnedConsumer<T, N> {}

impl<T, const N: usize> OwnedConsumer<T, N> {
    #[inline]
    pub fn try_pop(&mut self) -> Option<T> {
        // SAFETY: Sole consumer handle created by `split_owned`.
        unsafe { self.rb.pop_one() }
    }

    #[inline]
    pub fn try_pop_batch(&mut self, dst: &mut [T]) -> usize
    where
        T: Copy,
    {
        // SAFETY: Sole consumer handle created by `split_owned`.
        unsafe { self.rb.pop_batch(dst) }
    }

    #[inline]
    pub fn try_pop_batch_uninit(&mut self, dst: &mut [MaybeUninit<T>]) -> usize {
        // SAFETY: Sole consumer handle created by `split_owned`.
        unsafe { self.rb.pop_batch_uninit(dst) }
    }

    #[inline]
    #[must_use]
    pub const fn capacity(&self) -> usize {
        N
    }
}

#[cfg(all(test, not(feature = "loom")))]
mod tests {
    use super::*;
    use crate::ArenaConfig;
    use core::sync::atomic::{AtomicUsize, Ordering as StdOrdering};

    #[test]
    fn cache_line_separation_and_alignment() {
        let arena = ArenaMemory::new(ArenaConfig::new(64 * 1024)).expect("arena");
        let rb: &mut SpscRingBuffer<u64, 64> = SpscRingBuffer::new_in(&arena).expect("spsc");
        let (prod_addr, cons_addr, ring_addr) = rb.cache_line_addresses();

        assert_eq!(prod_addr % CACHE_LINE_SIZE, 0);
        assert_eq!(cons_addr % CACHE_LINE_SIZE, 0);
        assert_eq!(ring_addr % CACHE_LINE_SIZE, 0);
        assert_eq!(cons_addr - prod_addr, CACHE_LINE_SIZE);
        assert_eq!(ring_addr - cons_addr, CACHE_LINE_SIZE);
    }

    #[test]
    fn batch_wraparound_and_exact_fifo_order() {
        let mut rb = SpscRingBuffer::<u64, 8>::new();
        let (mut prod, mut cons) = rb.split();

        assert_eq!(prod.try_push_batch(&[1, 2, 3, 4, 5]), 5);

        let mut out = [0u64; 3];
        assert_eq!(cons.try_pop_batch(&mut out), 3);
        assert_eq!(out, [1, 2, 3]);

        // Forces ring wrap-around across index 7 -> 0.
        assert_eq!(prod.try_push_batch(&[6, 7, 8, 9, 10, 11, 12]), 6);
        assert_eq!(prod.try_push(99), Err(99));

        let mut all = [0u64; 8];
        assert_eq!(cons.try_pop_batch(&mut all), 8);
        assert_eq!(all, [4, 5, 6, 7, 8, 9, 10, 11]);
        assert_eq!(cons.try_pop(), None);
    }

    #[test]
    fn non_copy_drop_accounts_for_remaining_items() {
        static LIVE: AtomicUsize = AtomicUsize::new(0);

        struct Tracked(u64);
        impl Tracked {
            fn new(id: u64) -> Self {
                LIVE.fetch_add(1, StdOrdering::Relaxed);
                Self(id)
            }
        }
        impl Drop for Tracked {
            fn drop(&mut self) {
                LIVE.fetch_sub(1, StdOrdering::Relaxed);
            }
        }

        {
            let mut rb = SpscRingBuffer::<Tracked, 8>::new();
            let (mut prod, mut cons) = rb.split();

            for i in 0..6 {
                assert!(prod.try_push(Tracked::new(i)).is_ok());
            }
            assert_eq!(LIVE.load(StdOrdering::Relaxed), 6);

            let first = cons.try_pop().unwrap();
            assert_eq!(first.0, 0);
            drop(first);
            assert_eq!(LIVE.load(StdOrdering::Relaxed), 5);

            // Pop 2 via uninit batch.
            let mut buf = [MaybeUninit::uninit(), MaybeUninit::uninit()];
            assert_eq!(cons.try_pop_batch_uninit(&mut buf), 2);
            // SAFETY: First 2 entries were initialized by `try_pop_batch_uninit`.
            unsafe {
                assert_eq!(buf[0].assume_init_read().0, 1);
                assert_eq!(buf[1].assume_init_read().0, 2);
            }
            assert_eq!(LIVE.load(StdOrdering::Relaxed), 3);
            // Remaining 3 items (3, 4, 5) must be dropped by SpscRingBuffer::drop.
        }

        assert_eq!(LIVE.load(StdOrdering::Relaxed), 0);
    }
}
