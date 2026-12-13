use core::mem::{align_of, size_of};
use mem_infra::{ArenaMemory, MemError, CACHE_LINE_SIZE};

pub const SUB_BUCKET_BITS: u32 = 6;
pub const SUB_BUCKETS: usize = 1 << SUB_BUCKET_BITS; // 64
pub const NUM_MAGNITUDES: usize = 32; // Covers 0 ns .. ~137 seconds
pub const TOTAL_BUCKETS: usize = SUB_BUCKETS * NUM_MAGNITUDES; // 2048
                                                               // Storage footprint: approximately 16 KiB.

/// Summary percentiles extracted in pure integer nanoseconds.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct LatencySummary {
    pub count: u64,
    pub min_ns: u64,
    pub mean_ns: u64,
    pub p50_ns: u64,
    pub p90_ns: u64,
    pub p99_ns: u64,
    pub p99_9_ns: u64,
    pub p99_99_ns: u64,
    pub max_ns: u64,
}

/// Pre-allocated, zero-allocation HDR-style log-linear fixed-bucket histogram (100% integer math).
#[repr(C, align(64))]
pub struct HdrHistogramFixed {
    count: u64,
    min_ns: u64,
    max_ns: u64,
    sum_lo: u64,
    sum_hi: u64,
    _pad: [u64; 3],
    buckets: [u64; TOTAL_BUCKETS],
}

const _: () = {
    assert!(align_of::<HdrHistogramFixed>() == 64);
    assert!(size_of::<HdrHistogramFixed>().is_multiple_of(64));
};

impl HdrHistogramFixed {
    /// Initializes a zeroed histogram in-place (used when carving inside `ArenaMemory`).
    #[inline]
    pub fn reset(&mut self) {
        self.count = 0;
        self.min_ns = u64::MAX;
        self.max_ns = 0;
        self.sum_lo = 0;
        self.sum_hi = 0;
        self.buckets.fill(0);
    }

    /// Maps a nanosecond sample to its log-linear HDR bucket index in 𝑂(1) using `leading_zeros()`.
    #[inline(always)]
    #[must_use]
    pub const fn bucket_index(value_ns: u64) -> usize {
        if value_ns < SUB_BUCKETS as u64 {
            return value_ns as usize;
        }
        let msb = 63 - value_ns.leading_zeros();
        let shift = msb - SUB_BUCKET_BITS;
        let mag = (shift + 1) as usize;
        if mag >= NUM_MAGNITUDES {
            return TOTAL_BUCKETS - 1;
        }
        let sub = ((value_ns >> shift) & ((SUB_BUCKETS as u64) - 1)) as usize;
        (mag << SUB_BUCKET_BITS) | sub
    }

    /// Returns the representative nanosecond value for `bucket_idx`.
    #[inline(always)]
    #[must_use]
    pub const fn bucket_value_ns(bucket_idx: usize) -> u64 {
        if bucket_idx < SUB_BUCKETS {
            return bucket_idx as u64;
        }
        let mag = bucket_idx >> SUB_BUCKET_BITS;
        let sub = bucket_idx & (SUB_BUCKETS - 1);
        let shift = (mag - 1) as u32;
        let low = ((SUB_BUCKETS + sub) as u64) << shift;
        let half_step = if shift == 0 { 0 } else { 1u64 << (shift - 1) };
        low.saturating_add(half_step)
    }

    /// Records a single nanosecond latency observation with zero allocations and zero floats.
    #[inline(always)]
    pub fn record(&mut self, value_ns: u64) {
        let idx = Self::bucket_index(value_ns);
        self.buckets[idx] = self.buckets[idx].wrapping_add(1);
        self.count = self.count.wrapping_add(1);
        if value_ns < self.min_ns {
            self.min_ns = value_ns;
        }
        if value_ns > self.max_ns {
            self.max_ns = value_ns;
        }
        let (new_lo, carry) = self.sum_lo.overflowing_add(value_ns);
        self.sum_lo = new_lo;
        self.sum_hi = self.sum_hi.wrapping_add(carry as u64);
    }

    #[inline]
    #[must_use]
    pub const fn count(&self) -> u64 {
        self.count
    }

    #[inline]
    #[must_use]
    pub const fn mean_ns(&self) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let sum: u128 = ((self.sum_hi as u128) << 64) | (self.sum_lo as u128);
        (sum / (self.count as u128)) as u64
    }

    /// Queries the value at percentile `ppm` in parts-per-million (`500_000` = p50, `999_000` = p99.9).
    #[must_use]
    pub fn value_at_percentile_ppm(&self, ppm: u32) -> u64 {
        if self.count == 0 {
            return 0;
        }
        let clamped_ppm = ppm.min(1_000_000) as u128;
        let target_rank = ((self.count as u128) * clamped_ppm)
            .div_ceil(1_000_000)
            .max(1) as u64;

        let mut cumulative = 0u64;
        for (idx, &c) in self.buckets.iter().enumerate() {
            if c == 0 {
                continue;
            }
            cumulative += c;
            if cumulative >= target_rank {
                return Self::bucket_value_ns(idx).clamp(self.min_ns, self.max_ns);
            }
        }
        self.max_ns
    }

    #[must_use]
    pub fn summary(&self) -> LatencySummary {
        if self.count == 0 {
            return LatencySummary::default();
        }
        LatencySummary {
            count: self.count,
            min_ns: self.min_ns,
            mean_ns: self.mean_ns(),
            p50_ns: self.value_at_percentile_ppm(500_000),
            p90_ns: self.value_at_percentile_ppm(900_000),
            p99_ns: self.value_at_percentile_ppm(990_000),
            p99_9_ns: self.value_at_percentile_ppm(999_000),
            p99_99_ns: self.value_at_percentile_ppm(999_900),
            max_ns: self.max_ns,
        }
    }
}

/// Complete stage-by-stage latency telemetry block pre-allocated inside `ArenaMemory`.
#[repr(C, align(64))]
pub struct StageHistograms {
    pub ingest: HdrHistogramFixed,
    pub decode: HdrHistogramFixed,
    pub book_update: HdrHistogramFixed,
    pub strategy_eval: HdrHistogramFixed,
    pub match_sim: HdrHistogramFixed,
    pub end_to_end: HdrHistogramFixed,
}

/// Snapshot of all stage latency summaries.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct StageSummaries {
    pub ingest: LatencySummary,
    pub decode: LatencySummary,
    pub book_update: LatencySummary,
    pub strategy_eval: LatencySummary,
    pub match_sim: LatencySummary,
    pub end_to_end: LatencySummary,
}

impl StageHistograms {
    #[inline]
    #[must_use]
    pub const fn required_bytes() -> usize {
        size_of::<Self>() + 128
    }

    /// Carves and initializes all 6 fixed-bucket HDR histograms inside `arena` during `SimPhase::Init`.
    #[allow(clippy::mut_from_ref, clippy::needless_lifetimes)]
    pub fn new_in<'arena>(arena: &'arena ArenaMemory) -> Result<&'arena mut Self, MemError> {
        let ptr = arena.alloc_zeroed_array::<Self, CACHE_LINE_SIZE>(1)?;
        // SAFETY: Exclusively owned, 64-byte aligned, zero-initialized allocation valid for `'arena`.
        let hists = unsafe { &mut *ptr.as_ptr() };
        hists.reset_all();
        Ok(hists)
    }

    pub fn reset_all(&mut self) {
        self.ingest.reset();
        self.decode.reset();
        self.book_update.reset();
        self.strategy_eval.reset();
        self.match_sim.reset();
        self.end_to_end.reset();
    }

    #[must_use]
    pub fn summaries(&self) -> StageSummaries {
        StageSummaries {
            ingest: self.ingest.summary(),
            decode: self.decode.summary(),
            book_update: self.book_update.summary(),
            strategy_eval: self.strategy_eval.summary(),
            match_sim: self.match_sim.summary(),
            end_to_end: self.end_to_end.summary(),
        }
    }
}
