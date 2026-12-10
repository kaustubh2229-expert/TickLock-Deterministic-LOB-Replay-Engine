use core::marker::PhantomData;
use core::mem::{align_of, size_of};
use core::ptr::NonNull;
use core_types::{Price, Qty, Side, SymbolId, TimestampNs};
use matching_sim::TimeInForce;
use mem_infra::{ArenaMemory, MemError, CACHE_LINE_SIZE};

/// Discriminant for scheduled dual-leg events in `EventScheduler`.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum ScheduledKind {
    #[default]
    FeedArrival = 0,
    SubmitLimit = 1,
    SubmitMarket = 2,
    CancelOrder = 3,
    ModifyOrder = 4,
    ExecReportArrival = 5,
}

/// Cache-line-aligned (`64B`) scheduled command or delayed feed event.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ScheduledEvent {
    pub delivery_ts: TimestampNs, // offset 0..8 (primary min-heap key)
    pub origin_ts: TimestampNs,   // offset 8..16 (originating exchange or strategy timestamp)
    pub seq_tiebreak: u64,        // offset 16..24 (strict monotonic FIFO tie-breaker)
    pub order_id: u64,            // offset 24..32 (StrategyOrderId or historical OrderId)
    pub price: Price,             // offset 32..40
    pub qty: Qty,                 // offset 40..48
    pub aux_u64: u64,             // offset 48..56 (feed seq / payload offset / status code)
    pub symbol_id: SymbolId,      // offset 56..60
    pub kind: ScheduledKind,      // offset 60..61
    pub side: Side,               // offset 61..62
    pub tif: TimeInForce,         // offset 62..63
    pub flags: u8,                // offset 63..64
}

const _: () = {
    assert!(size_of::<ScheduledEvent>() == 64);
    assert!(align_of::<ScheduledEvent>() == 64);
};

/// Fixed-capacity deterministic binary min-heap backed by `ArenaMemory` (zero heap touches).
pub struct EventScheduler<'arena> {
    heap: NonNull<ScheduledEvent>,
    len: usize,
    capacity: usize,
    next_seq: u64,
    _marker: PhantomData<&'arena mut [ScheduledEvent]>,
}

// SAFETY: Exclusively owns its arena slice for `'arena`. unsafe impl Send for EventScheduler<'_> {}

impl<'arena> EventScheduler<'arena> {
    #[inline]
    #[must_use]
    pub const fn required_bytes(capacity: usize) -> usize {
        capacity * size_of::<ScheduledEvent>() + 128
    }

    pub fn new_in(arena: &'arena ArenaMemory, capacity: usize) -> Result<Self, MemError> {
        if capacity == 0 {
            return Err(MemError::ZeroCapacity);
        }
        let heap = arena.alloc_zeroed_array::<ScheduledEvent, CACHE_LINE_SIZE>(capacity)?;
        Ok(Self {
            heap,
            len: 0,
            capacity,
            next_seq: 0,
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
    pub const fn capacity(&self) -> usize {
        self.capacity
    }

    #[inline]
    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[inline]
    #[must_use]
    pub fn peek(&self) -> Option<&ScheduledEvent> {
        if self.len == 0 {
            None
        } else {
            // SAFETY: `self.len > 0` guarantees slot 0 is initialized.
            unsafe { Some(&*self.heap.as_ptr()) }
        }
    }

    #[inline]
    #[must_use]
    pub fn next_delivery_ts(&self) -> Option<TimestampNs> {
        self.peek().map(|e| e.delivery_ts)
    }

    /// Schedules an event in 𝑂(log 𝑁) time, assigning a monotonic `seq_tiebreak`.
    #[inline]
    pub fn schedule(&mut self, mut event: ScheduledEvent) -> Result<u64, MemError> {
        if self.len >= self.capacity {
            return Err(MemError::SlabExhausted);
        }
        let seq = self.next_seq;
        self.next_seq = self.next_seq.wrapping_add(1);
        event.seq_tiebreak = seq;

        let mut idx = self.len;
        self.len += 1;

        // SAFETY: `idx < self.len <= self.capacity`.
        unsafe {
            *self.heap.as_ptr().add(idx) = event;
        }
        self.sift_up(idx);
        Ok(seq)
    }

    /// Pops the earliest scheduled event in 𝑂(log 𝑁) time.
    #[inline]
    pub fn pop(&mut self) -> Option<ScheduledEvent> {
        if self.len == 0 {
            return None;
        }
        // SAFETY: `self.len > 0`; swapping root with last element and sifting down preserves heap invariant.
        unsafe {
            let root = *self.heap.as_ptr();
            self.len -= 1;
            if self.len > 0 {
                let last = *self.heap.as_ptr().add(self.len);
                *self.heap.as_ptr() = last;
                self.sift_down(0);
            }
            Some(root)
        }
    }

    /// Pops the earliest event iff `delivery_ts <= now`.
    #[inline]
    pub fn pop_due(&mut self, now: TimestampNs) -> Option<ScheduledEvent> {
        if self.peek()?.delivery_ts <= now {
            self.pop()
        } else {
            None
        }
    }

    #[inline(always)]
    fn is_earlier(a: &ScheduledEvent, b: &ScheduledEvent) -> bool {
        (a.delivery_ts.0, a.seq_tiebreak) < (b.delivery_ts.0, b.seq_tiebreak)
    }

    #[inline]
    fn sift_up(&mut self, mut idx: usize) {
        // SAFETY: All parent and child indices remain strictly `< self.len <= self.capacity`.
        unsafe {
            let base = self.heap.as_ptr();
            while idx > 0 {
                let parent = (idx - 1) >> 1;
                if Self::is_earlier(&*base.add(idx), &*base.add(parent)) {
                    core::ptr::swap(base.add(idx), base.add(parent));
                    idx = parent;
                } else {
                    break;
                }
            }
        }
    }

    #[inline]
    fn sift_down(&mut self, mut idx: usize) {
        // SAFETY: Child bounds are checked against `self.len <= self.capacity` before dereferencing.
        unsafe {
            let base = self.heap.as_ptr();
            loop {
                let left = (idx << 1) + 1;
                if left >= self.len {
                    break;
                }
                let right = left + 1;
                let smallest =
                    if right < self.len && Self::is_earlier(&*base.add(right), &*base.add(left)) {
                        right
                    } else {
                        left
                    };

                if Self::is_earlier(&*base.add(smallest), &*base.add(idx)) {
                    core::ptr::swap(base.add(idx), base.add(smallest));
                    idx = smallest;
                } else {
                    break;
                }
            }
        }
    }
}
