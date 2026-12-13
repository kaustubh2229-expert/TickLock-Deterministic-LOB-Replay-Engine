//! Deterministic timestamp normalization and multi-feed replay primitives.
//!
//! The hot path uses caller-owned fixed-capacity storage.  No `Vec`, heap allocation, or wall
//! clock is consulted after construction, which makes replay ordering reproducible.

use core_types::{SequenceNum, TimestampNs};

/// A monotonic affine clock alignment model.  The current implementation intentionally uses a
/// unit slope: exchange timestamps and NIC timestamps are both nanoseconds, so calibration only
/// estimates the deterministic offset between their epochs.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct ClockAligner {
    offset_ns: i128,
    last_normalized: TimestampNs,
    initialized: bool,
}

impl ClockAligner {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            offset_ns: 0,
            last_normalized: TimestampNs::ZERO,
            initialized: false,
        }
    }

    /// Adds one exchange/NIC timestamp pair to the model.
    pub fn observe_pair(&mut self, nic_ts: TimestampNs, exchange_ts: TimestampNs) {
        self.offset_ns = i128::from(exchange_ts.0) - i128::from(nic_ts.0);
    }

    /// Returns the calibrated timestamp, clamped to preserve causal monotonicity.
    #[must_use]
    pub fn normalize(&mut self, nic_ts: TimestampNs) -> TimestampNs {
        let raw = (i128::from(nic_ts.0) + self.offset_ns).clamp(0, i128::from(u64::MAX)) as u64;
        let normalized = TimestampNs(raw.max(self.last_normalized.0));
        self.last_normalized = normalized;
        self.initialized = true;
        normalized
    }

    #[must_use]
    pub const fn offset_ns(&self) -> i128 {
        self.offset_ns
    }

    pub fn reset(&mut self) {
        *self = Self::new();
    }
}

/// Stable total-order key used by all multi-venue replay merges.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MergeKey {
    pub timestamp: TimestampNs,
    pub venue_id: u16,
    pub sequence_number: SequenceNum,
    pub stream_id: u16,
}

impl MergeKey {
    #[inline]
    fn less_than(self, rhs: Self) -> bool {
        (
            self.timestamp,
            self.venue_id,
            self.sequence_number,
            self.stream_id,
        ) < (
            rhs.timestamp,
            rhs.venue_id,
            rhs.sequence_number,
            rhs.stream_id,
        )
    }
}

/// A fixed-capacity binary min-heap.  The caller supplies the backing array, so pushing and
/// popping are allocation-free and deterministic.
pub struct MergeHeap<'a, T: Copy> {
    slots: &'a mut [Option<(MergeKey, T)>],
    len: usize,
}

impl<'a, T: Copy> MergeHeap<'a, T> {
    pub fn new(slots: &'a mut [Option<(MergeKey, T)>]) -> Self {
        for slot in slots.iter_mut() {
            *slot = None;
        }
        Self { slots, len: 0 }
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn push(&mut self, key: MergeKey, value: T) -> Result<(), (MergeKey, T)> {
        if self.len == self.slots.len() {
            return Err((key, value));
        }
        let mut idx = self.len;
        self.slots[idx] = Some((key, value));
        self.len += 1;
        while idx > 0 {
            let parent = (idx - 1) / 2;
            if !self.key_at(idx).less_than(self.key_at(parent)) {
                break;
            }
            self.slots.swap(idx, parent);
            idx = parent;
        }
        Ok(())
    }

    pub fn pop(&mut self) -> Option<(MergeKey, T)> {
        if self.len == 0 {
            return None;
        }
        let result = self.slots[0].take();
        self.len -= 1;
        if self.len > 0 {
            self.slots[0] = self.slots[self.len].take();
            let mut idx = 0;
            loop {
                let left = idx * 2 + 1;
                if left >= self.len {
                    break;
                }
                let right = left + 1;
                let child = if right < self.len && self.key_at(right).less_than(self.key_at(left)) {
                    right
                } else {
                    left
                };
                if !self.key_at(child).less_than(self.key_at(idx)) {
                    break;
                }
                self.slots.swap(child, idx);
                idx = child;
            }
        }
        result
    }

    #[inline]
    fn key_at(&self, idx: usize) -> MergeKey {
        self.slots[idx].expect("heap slot initialized").0
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum RecoveryState {
    Healthy,
    GapDetected,
    RetransmissionPending,
    Stale,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct RetransmissionRequest {
    pub first_missing: SequenceNum,
    pub last_missing: SequenceNum,
}

/// Explicit multicast recovery state machine.  A gap invalidates the book until a contiguous
/// recovery packet arrives; out-of-order packets do not silently repair the cursor.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct FeedRecovery {
    next_expected: Option<SequenceNum>,
    state: RecoveryState,
    last_request: Option<RetransmissionRequest>,
}

impl FeedRecovery {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            next_expected: None,
            state: RecoveryState::Healthy,
            last_request: None,
        }
    }
    #[must_use]
    pub const fn state(&self) -> RecoveryState {
        self.state
    }
    #[must_use]
    pub const fn book_is_stale(&self) -> bool {
        matches!(
            self.state,
            RecoveryState::GapDetected
                | RecoveryState::RetransmissionPending
                | RecoveryState::Stale
        )
    }
    #[must_use]
    pub const fn last_request(&self) -> Option<RetransmissionRequest> {
        self.last_request
    }

    pub fn observe(&mut self, seq: SequenceNum) {
        if matches!(
            self.state,
            RecoveryState::GapDetected | RecoveryState::RetransmissionPending
        ) {
            let Some(expected) = self.next_expected else {
                return;
            };
            if seq != expected {
                return;
            }
            self.next_expected = seq.checked_next();
            if self
                .last_request
                .is_some_and(|request| seq == request.last_missing)
            {
                self.state = RecoveryState::Healthy;
                self.last_request = None;
            }
            return;
        }

        match self.next_expected {
            None => self.next_expected = seq.checked_next(),
            Some(expected) if seq == expected => self.next_expected = seq.checked_next(),
            Some(expected) if seq.0 > expected.0 => {
                self.last_request = Some(RetransmissionRequest {
                    first_missing: expected,
                    last_missing: SequenceNum(seq.0 - 1),
                });
                self.state = RecoveryState::GapDetected;
                // Keep the first missing sequence as the recovery cursor. The packet that
                // revealed the gap is intentionally not treated as a recovery packet.
                self.next_expected = Some(expected);
            }
            Some(_) => self.state = RecoveryState::Stale,
        }
    }

    pub fn request_retransmission(&mut self) -> Option<RetransmissionRequest> {
        if self.state == RecoveryState::GapDetected {
            self.state = RecoveryState::RetransmissionPending;
        }
        self.last_request
    }

    pub fn mark_snapshot_recovered(&mut self, next_expected: SequenceNum) {
        self.next_expected = Some(next_expected);
        self.state = RecoveryState::Healthy;
        self.last_request = None;
    }
}

impl Default for FeedRecovery {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn alignment_and_merge_are_monotonic_and_tie_broken() {
        let mut aligner = ClockAligner::new();
        aligner.observe_pair(TimestampNs(1_000), TimestampNs(2_000));
        assert_eq!(aligner.normalize(TimestampNs(1_100)), TimestampNs(2_100));
        assert_eq!(aligner.normalize(TimestampNs(900)), TimestampNs(2_100));

        let mut storage = [None; 3];
        let mut heap = MergeHeap::new(&mut storage);
        let k = |venue_id| MergeKey {
            timestamp: TimestampNs(10),
            venue_id,
            sequence_number: SequenceNum(1),
            stream_id: 0,
        };
        heap.push(k(2), 2).unwrap();
        heap.push(k(1), 1).unwrap();
        assert_eq!(heap.pop().unwrap().1, 1);
        assert_eq!(heap.pop().unwrap().1, 2);
    }

    #[test]
    fn recovery_requests_gaps_and_invalidates_book() {
        let mut r = FeedRecovery::new();
        r.observe(SequenceNum(10));
        r.observe(SequenceNum(12));
        assert!(r.book_is_stale());
        assert_eq!(
            r.request_retransmission().unwrap().first_missing,
            SequenceNum(11)
        );
        r.observe(SequenceNum(11));
        r.observe(SequenceNum(12));
        assert!(!r.book_is_stale());
        assert_eq!(r.last_request(), None);
        r.observe(SequenceNum(15));
        assert!(r.book_is_stale());
        r.mark_snapshot_recovered(SequenceNum(13));
        assert!(!r.book_is_stale());
    }
}
