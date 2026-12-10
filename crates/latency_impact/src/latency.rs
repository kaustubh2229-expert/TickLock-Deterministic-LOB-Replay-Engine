use crate::prng::{exp_1e8, Xoroshiro256StarStar};
use core::mem::{align_of, size_of};
use core_types::{TimestampNs, SCALE_FACTOR_I128};

/// Wire leg discriminant.
#[repr(u8)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum LatencyLeg {
    #[default]
    InboundFeed = 0,
    OutboundOrder = 1,
}

/// Cache-line-aligned (`64B`) latency sample record for deterministic telemetry logging.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct LatencySample {
    pub origin_ts: TimestampNs,   // offset 0..8
    pub delivery_ts: TimestampNs, // offset 8..16
    pub latency_ns: u64,          // offset 16..24
    pub leg: LatencyLeg,          // offset 24..25
    pub _pad: [u8; 39],           // offset 25..64
}

impl Default for LatencySample {
    fn default() -> Self {
        Self {
            origin_ts: TimestampNs::ZERO,
            delivery_ts: TimestampNs::ZERO,
            latency_ns: 0,
            leg: LatencyLeg::default(),
            _pad: [0; 39],
        }
    }
}

const _: () = {
    assert!(size_of::<LatencySample>() == 64);
    assert!(align_of::<LatencySample>() == 64);
};

/// Sampling mode for empirical replay-measured NIC jitter traces.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum TraceReplayMode {
    /// Walks the trace slice sequentially, wrapping deterministically at the end.
    Sequential,
    /// Bootstraps samples uniformly via `Xoroshiro256StarStar`.
    RandomBootstrap,
}

/// Configurable empirical latency/jitter distribution (zero floats, zero heap).
#[derive(Copy, Clone, Debug)]
pub enum LatencyProfile<'a> {
    /// Fixed deterministic wire + processing delay in nanoseconds.
    Constant { latency_ns: u64 },
    /// Fixed-point log-normal approximation: `latency = clamp(median_ns * exp(sigma * Z), min_ns, max_ns)`.
    /// `sigma_1e8` is the log-space standard deviation at `10^-8` scale (e.g., `25_000_000` = `0.25`).
    LogNormalFixed {
        median_ns: u64,
        sigma_1e8: i64,
        min_ns: u64,
        max_ns: u64,
    },
    /// Replay-measured empirical NIC jitter trace (`&'a [u64]` in nanoseconds) + optional base offset.
    NicJitterTrace {
        samples_ns: &'a [u64],
        base_offset_ns: u64,
        mode: TraceReplayMode,
    },
}

impl<'a> LatencyProfile<'a> {
    #[inline]
    #[must_use]
    pub const fn constant(latency_ns: u64) -> Self {
        Self::Constant { latency_ns }
    }

    #[inline]
    #[must_use]
    pub const fn log_normal(median_ns: u64, sigma_1e8: i64, min_ns: u64, max_ns: u64) -> Self {
        Self::LogNormalFixed {
            median_ns,
            sigma_1e8,
            min_ns,
            max_ns,
        }
    }

    #[inline]
    #[must_use]
    pub const fn nic_trace(
        samples_ns: &'a [u64],
        base_offset_ns: u64,
        mode: TraceReplayMode,
    ) -> Self {
        Self::NicJitterTrace {
            samples_ns,
            base_offset_ns,
            mode,
        }
    }
}

/// Asymmetric dual-leg wire latency & jitter sampler driven by an explicit `Xoroshiro256StarStar` seed.
/// Enforces optional per-leg FIFO wire monotonicity so TCP/session packets never overtake prior messages
/// on the same physical link unless out-of-order delivery is explicitly permitted.
#[derive(Copy, Clone, Debug)]
pub struct DualLegLatencyModel<'a> {
    feed_profile: LatencyProfile<'a>,
    order_profile: LatencyProfile<'a>,
    rng: Xoroshiro256StarStar,
    feed_trace_cursor: usize,
    order_trace_cursor: usize,
    enforce_wire_fifo: bool,
    last_feed_delivery_ts: TimestampNs,
    last_order_delivery_ts: TimestampNs,
}

impl<'a> DualLegLatencyModel<'a> {
    #[must_use]
    pub const fn new(
        feed_profile: LatencyProfile<'a>,
        order_profile: LatencyProfile<'a>,
        seed: u64,
        enforce_wire_fifo: bool,
    ) -> Self {
        Self {
            feed_profile,
            order_profile,
            rng: Xoroshiro256StarStar::from_seed(seed),
            feed_trace_cursor: 0,
            order_trace_cursor: 0,
            enforce_wire_fifo,
            last_feed_delivery_ts: TimestampNs::ZERO,
            last_order_delivery_ts: TimestampNs::ZERO,
        }
    }

    /// Samples inbound market-data latency (`feed_latency_ns`) for an event originating at `exchange_ts`.
    #[inline]
    pub fn sample_feed(&mut self, exchange_ts: TimestampNs) -> LatencySample {
        let raw_lat = Self::sample_profile(
            self.feed_profile,
            &mut self.rng,
            &mut self.feed_trace_cursor,
        );
        let mut delivery = exchange_ts.saturating_add(raw_lat);
        if self.enforce_wire_fifo && delivery < self.last_feed_delivery_ts {
            delivery = self.last_feed_delivery_ts;
        }
        self.last_feed_delivery_ts = delivery;
        LatencySample {
            origin_ts: exchange_ts,
            delivery_ts: delivery,
            latency_ns: delivery.saturating_sub(exchange_ts),
            leg: LatencyLeg::InboundFeed,
            _pad: [0u8; 39],
        }
    }

    /// Samples outbound order-gateway latency (`order_latency_ns`) for a command emitted at `strategy_ts`.
    #[inline]
    pub fn sample_order(&mut self, strategy_ts: TimestampNs) -> LatencySample {
        let raw_lat = Self::sample_profile(
            self.order_profile,
            &mut self.rng,
            &mut self.order_trace_cursor,
        );
        let mut delivery = strategy_ts.saturating_add(raw_lat);
        if self.enforce_wire_fifo && delivery < self.last_order_delivery_ts {
            delivery = self.last_order_delivery_ts;
        }
        self.last_order_delivery_ts = delivery;
        LatencySample {
            origin_ts: strategy_ts,
            delivery_ts: delivery,
            latency_ns: delivery.saturating_sub(strategy_ts),
            leg: LatencyLeg::OutboundOrder,
            _pad: [0u8; 39],
        }
    }

    /// Exposes PRNG state for deterministic seed-reproducibility verification.
    #[inline]
    #[must_use]
    pub const fn prng_state(&self) -> [u64; 4] {
        self.rng.state()
    }

    #[inline]
    fn sample_profile(
        profile: LatencyProfile<'_>,
        rng: &mut Xoroshiro256StarStar,
        trace_cursor: &mut usize,
    ) -> u64 {
        match profile {
            LatencyProfile::Constant { latency_ns } => latency_ns,
            LatencyProfile::LogNormalFixed {
                median_ns,
                sigma_1e8,
                min_ns,
                max_ns,
            } => {
                let z_1e8 = rng.next_std_normal_1e8();
                // exponent = (sigma_1e8 * z_1e8) / 10^8
                let exponent_1e8 = (((sigma_1e8 as i128) * (z_1e8 as i128)) / SCALE_FACTOR_I128)
                    .clamp(i64::MIN as i128, i64::MAX as i128)
                    as i64;
                let mult_1e8 = exp_1e8(exponent_1e8) as u128;
                let raw = ((median_ns as u128) * mult_1e8) / (SCALE_FACTOR_I128 as u128);
                let hi = max_ns.max(min_ns);
                (raw.min(u64::MAX as u128) as u64).clamp(min_ns, hi)
            }
            LatencyProfile::NicJitterTrace {
                samples_ns,
                base_offset_ns,
                mode,
            } => {
                if samples_ns.is_empty() {
                    return base_offset_ns;
                }
                let jitter = match mode {
                    TraceReplayMode::Sequential => {
                        let idx = *trace_cursor % samples_ns.len();
                        *trace_cursor = trace_cursor.wrapping_add(1);
                        samples_ns[idx]
                    }
                    TraceReplayMode::RandomBootstrap => {
                        let idx = rng.next_bounded(samples_ns.len() as u64) as usize;
                        samples_ns[idx]
                    }
                };
                base_offset_ns.saturating_add(jitter)
            }
        }
    }
}
