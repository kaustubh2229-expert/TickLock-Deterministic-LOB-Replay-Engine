#![no_std]
#![forbid(unsafe_code)]
#![deny(
     clippy::float_arithmetic,
     clippy::float_cmp,
     clippy::cast_possible_truncation
)]

use core::convert::TryFrom;

/// Fixed-point scaling factor: 1.0 == 100_000_000 (10^-8 resolution).
pub const SCALE_FACTOR: i64 = 100_000_000;
/// `i128` mirror of `SCALE_FACTOR` for widened intermediate math.
pub const SCALE_FACTOR_I128: i128 = 100_000_000;
/// Number of fractional decimal digits.
pub const SCALE_DECIMALS: u32 = 8;

/// Monotonic order identifier.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct OrderId(pub u64);

/// Compact instrument/symbol identifier.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct SymbolId(pub u32);

/// Feed or matching-engine sequence number.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct SequenceNum(pub u64);

impl SequenceNum {
    #[inline]
    #[must_use]
    pub const fn checked_next(self) -> Option<Self> {
        match self.0.checked_add(1) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }
}

/// Nanosecond timestamp sourced strictly from packet/feed metadata.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct TimestampNs(pub u64);

impl TimestampNs {
    pub const ZERO: Self = Self(0);

    #[inline]
    #[must_use]
    pub const fn as_nanos(self) -> u64 {
        self.0
    }

    #[inline]
    #[must_use]
    pub const fn checked_add(self, delta_ns: u64) -> Option<Self> {
        match self.0.checked_add(delta_ns) {
            Some(v) => Some(Self(v)),
            None => None,
        }
    }

    #[inline]
    #[must_use]
    pub const fn saturating_add(self, delta_ns: u64) -> Self {
        Self(self.0.saturating_add(delta_ns))
    }

    #[inline]
    #[must_use]
    pub const fn checked_sub(self, earlier: Self) -> Option<u64> {
        self.0.checked_sub(earlier.0)
    }

    #[inline]
    #[must_use]
    pub const fn saturating_sub(self, earlier: Self) -> u64 {
        self.0.saturating_sub(earlier.0)
    }
}

/// Order book side with stable 1-byte FFI representation.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Side {
    Bid = 0,
    Ask = 1,
}

impl Default for Side {
    fn default() -> Self {
        Self::Bid
    }
}

impl Side {
    #[inline]
    #[must_use]
    pub const fn opposite(self) -> Self {
        match self {
             Self::Bid => Self::Ask,
             Self::Ask => Self::Bid,
        }
    }

   #[inline]
   #[must_use]
   pub const fn from_u8(raw: u8) -> Option<Self> {
       match raw {
           0 => Some(Self::Bid),
           1 => Some(Self::Ask),
           _ => None,
       }
   }
}

/// Inbound order action discriminant for FFI events.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum OrderAction {
    New = 0,
    Cancel = 1,
    Modify = 2,
    Trade = 3,
}

/// Outbound execution status discriminant for FFI reports.
#[repr(u8)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ExecStatus {
    New = 0,
    PartialFill = 1,
    Fill = 2,
    Canceled = 3,
    Rejected = 4,
}

/// Helper to build a fixed-point `10^-8` raw `i64` from whole and fractional parts.
/// Rejects mixed signs (e.g., `whole = -1, frac_1e8 = +50_000_000`) to prevent sign ambiguity.
#[inline]
const fn pack_fixed(whole: i64, frac_1e8: i64) -> Option<i64> {
    if frac_1e8 <= -SCALE_FACTOR || frac_1e8 >= SCALE_FACTOR {
        return None;
    }
    if (whole > 0 && frac_1e8 < 0) || (whole < 0 && frac_1e8 > 0) {
        return None;
    }
    let scaled_whole = match whole.checked_mul(SCALE_FACTOR) {
        Some(v) => v,
        None => return None,
    };
   scaled_whole.checked_add(frac_1e8)
}

/// Checked downcast from `i128` to `i64`.
#[inline]
fn try_i128_to_i64(val: i128) -> Option<i64> {
    i64::try_from(val).ok()
}

/// Saturating downcast from `i128` to `i64`.
#[inline]
const fn sat_i128_to_i64(val: i128) -> i64 {
    if val > i64::MAX as i128 {
        i64::MAX
    } else if val < i64::MIN as i128 {
        i64::MIN
    } else {
        #[allow(clippy::cast_possible_truncation)]
        {
            val as i64
        }
    }
}

/// Signed fixed-point price (`raw * 10^-8`). Signed representation supports spreads and basis prices.
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct Price(i64);

/// Signed fixed-point quantity (`raw * 10^-8`).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct Qty(i64);

/// Signed fixed-point notional value (`raw * 10^-8`).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct Notional(i64);

/// Signed fixed-point profit and loss (`raw * 10^-8`).
#[repr(transparent)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord,
Hash)]
pub struct Pnl(i64);

macro_rules! impl_fixed_point_core {
    ($name:ident) => {
        impl $name {
            pub const ZERO: Self = Self(0);
            pub const MIN: Self = Self(i64::MIN);
            pub const MAX: Self = Self(i64::MAX);

            #[inline]
            #[must_use]
            pub const fn from_raw(raw: i64) -> Self {
                Self(raw)
            }

            #[inline]
            #[must_use]
            pub const fn raw(self) -> i64 {
                self.0
            }

            #[inline]
            #[must_use]
            pub const fn from_whole(whole: i64) -> Option<Self> {
                match whole.checked_mul(SCALE_FACTOR) {
                    Some(v) => Some(Self(v)),
                    None => None,
                }
            }

            #[inline]
            #[must_use]
            pub const fn from_parts(whole: i64, frac_1e8: i64) ->
Option<Self> {
                match pack_fixed(whole, frac_1e8) {
                    Some(v) => Some(Self(v)),
                    None => None,
                }
            }

            #[inline]
            #[must_use]
            pub const fn checked_add(self, rhs: Self) -> Option<Self>
{
                match self.0.checked_add(rhs.0) {
                    Some(v) => Some(Self(v)),
                    None => None,
                }
            }

                #[inline]
                #[must_use]
                pub const fn saturating_add(self, rhs: Self) -> Self {
                    Self(self.0.saturating_add(rhs.0))
                }

                #[inline]
                #[must_use]
                pub const fn checked_sub(self, rhs: Self) -> Option<Self>
{
                     match self.0.checked_sub(rhs.0) {
                         Some(v) => Some(Self(v)),
                         None => None,
                     }
                }

                #[inline]
                #[must_use]
                pub const fn saturating_sub(self, rhs: Self) -> Self {
                    Self(self.0.saturating_sub(rhs.0))
                }

                #[inline]
                #[must_use]
                pub const fn checked_neg(self) -> Option<Self> {
                    match self.0.checked_neg() {
                        Some(v) => Some(Self(v)),
                        None => None,
                    }
                }
           }
     };
}

impl_fixed_point_core!(Price);
impl_fixed_point_core!(Qty);
impl_fixed_point_core!(Notional);
impl_fixed_point_core!(Pnl);

impl Price {
    /// Computes exact `i128` notional at `10^-8` scale (`(price * qty) / 10^8`, truncating toward zero).
    /// Note: `(i64 as i128) * (i64 as i128)` has max magnitude `2^126 < i128::MAX`, so the
    /// widened product never overflows `i128`.
    #[inline]
    #[must_use]
    pub const fn notional_i128(self, qty: Qty) -> i128 {
        ((self.0 as i128) * (qty.0 as i128)) / SCALE_FACTOR_I128
    }

    /// Checked notional calculation returning `None` if the rescaled result exceeds `i64` bounds.
    #[inline]
    #[must_use]
    pub fn checked_notional(self, qty: Qty) -> Option<Notional> {
        try_i128_to_i64(self.notional_i128(qty)).map(Notional)
    }

    /// Saturating notional calculation clamped to `[Notional::MIN, Notional::MAX]`.
    #[inline]
    #[must_use]
    pub const fn saturating_notional(self, qty: Qty) -> Notional {
        Notional(sat_i128_to_i64(self.notional_i128(qty)))
    }

    /// Computes exact `i128` PnL at `10^-8` scale using widened subtraction before multiplication.
    /// - `Side::Bid` (long): `(exit - entry) * qty / 10^8`
    /// - `Side::Ask` (short): `(entry - exit) * qty / 10^8`
    #[inline]
    #[must_use]
    pub const fn pnl_i128(entry: Self, exit: Self, qty: Qty, side:
Side) -> Option<i128> {
        let delta = match side {
            Side::Bid => (exit.0 as i128) - (entry.0 as i128),
            Side::Ask => (entry.0 as i128) - (exit.0 as i128),
        };
        match delta.checked_mul(qty.0 as i128) {
            Some(prod) => Some(prod / SCALE_FACTOR_I128),
            None => None,
        }
    }

    /// Checked PnL calculation returning `None` on `i64` overflow.
    #[inline]
    #[must_use]
    pub fn checked_pnl(entry: Self, exit: Self, qty: Qty, side: Side)
-> Option<Pnl> {
        let wide = Self::pnl_i128(entry, exit, qty, side)?;
        try_i128_to_i64(wide).map(Pnl)
    }

    /// Saturating PnL calculation clamped to `[Pnl::MIN, Pnl::MAX]`.
    #[inline]
    #[must_use]
    pub const fn saturating_pnl(entry: Self, exit: Self, qty: Qty,
side: Side) -> Pnl {
        match Self::pnl_i128(entry, exit, qty, side) {
             Some(wide) => Pnl(sat_i128_to_i64(wide)),
             None => {
                 // Only reachable if |delta| * |qty| exceeded i128::MAX; determine sign defensively.
                 let delta_pos = match side {
                     Side::Bid => exit.0 >= entry.0,
                     Side::Ask => entry.0 >= exit.0,
                 };
                 let qty_pos = qty.0 >= 0;
                 if delta_pos == qty_pos {
                     Pnl::MAX
                 } else {
                     Pnl::MIN
                 }
             }
        }
    }
}

/// Errors emitted by `DeterministicClock` on non-monotonic packet timestamps.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ClockError {
    NonMonotonic {
        current: TimestampNs,
        received: TimestampNs,
    },
}

/// Packet-driven simulation clock. Contains zero OS syscalls or `std::time` dependencies.
/// Aligned to 64 bytes to prevent false sharing when stored adjacent to hot worker counters.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct DeterministicClock {
    current_ns: TimestampNs,
    start_ns: TimestampNs,
    tick_count: u64,
    initialized: u8,
    _pad: [u8; 39],
}

impl Default for DeterministicClock {
    fn default() -> Self {
        Self::new()
    }
}

impl DeterministicClock {
    #[inline]
    #[must_use]
    pub const fn new() -> Self {
        Self {
            current_ns: TimestampNs::ZERO,
            start_ns: TimestampNs::ZERO,
            tick_count: 0,
            initialized: 0,
            _pad: [0u8; 39],
        }
    }

    #[inline]
    #[must_use]
    pub const fn now(&self) -> TimestampNs {
        self.current_ns
    }

    #[inline]
    #[must_use]
    pub const fn start_time(&self) -> TimestampNs {
        self.start_ns
    }

    #[inline]
    #[must_use]
    pub const fn elapsed_since_start(&self) -> u64 {
        self.current_ns.saturating_sub(self.start_ns)
    }

    #[inline]
    #[must_use]
    pub const fn tick_count(&self) -> u64 {
        self.tick_count
    }

    /// Advances the clock strictly monotonically to `packet_ts`.
    /// Returns the elapsed nanoseconds since the previous packet (0 on the first packet or identical timestamps).
    #[inline]
    pub fn advance(&mut self, packet_ts: TimestampNs) -> Result<u64,
ClockError> {
        if self.initialized == 0 {
            self.start_ns = packet_ts;
            self.current_ns = packet_ts;
            self.tick_count = 1;
            self.initialized = 1;
            return Ok(0);
        }

        if packet_ts.0 < self.current_ns.0 {
            return Err(ClockError::NonMonotonic {
                 current: self.current_ns,
                 received: packet_ts,
            });
        }

        let delta = packet_ts.0 - self.current_ns.0;
        self.current_ns = packet_ts;
        self.tick_count = self.tick_count.saturating_add(1);
        Ok(delta)
    }

    /// Clamping advance for multi-NIC capture streams with minor cross-feed skew.
    /// Never regresses `current_ns`.
    #[inline]
    pub fn advance_clamped(&mut self, packet_ts: TimestampNs) -> u64 {
        if self.initialized == 0 {
            self.start_ns = packet_ts;
            self.current_ns = packet_ts;
            self.tick_count = 1;
            self.initialized = 1;
            return 0;
        }

        self.tick_count = self.tick_count.saturating_add(1);
        if packet_ts.0 <= self.current_ns.0 {
            return 0;
        }

        let delta = packet_ts.0 - self.current_ns.0;
        self.current_ns = packet_ts;
        delta
    }

    /// Resets clock state for deterministic multi-run replay sweeps.
    #[inline]
    pub fn reset(&mut self) {
       *self = Self::new();
    }
}

/// Cache-line-aligned inbound market event crossing SPSC queues and the C++20 FFI boundary.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct MarketEvent {
    pub exchange_ts: TimestampNs, // offset 0..8
    pub recv_ts: TimestampNs,      // offset 8..16
    pub seq_num: SequenceNum,      // offset 16..24
    pub order_id: OrderId,         // offset 24..32
    pub price: Price,              // offset 32..40
    pub qty: Qty,                  // offset 40..48
    pub symbol_id: SymbolId,       // offset 48..52
    pub side: Side,                // offset 52..53
    pub action: OrderAction,       // offset 53..54
    pub flags: u16,                // offset 54..56
    pub _pad: [u8; 8],             // offset 56..64
}

impl MarketEvent {
    #[inline]
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub const fn new(
        exchange_ts: TimestampNs,
        recv_ts: TimestampNs,
        seq_num: SequenceNum,
        order_id: OrderId,
        price: Price,
        qty: Qty,
        symbol_id: SymbolId,
        side: Side,
        action: OrderAction,
        flags: u16,
    ) -> Self {
        Self {
            exchange_ts,
            recv_ts,
            seq_num,
            order_id,
            price,
            qty,
            symbol_id,
            side,
            action,
             flags,
             _pad: [0u8; 8],
        }
   }
}

/// Cache-line-aligned outbound execution report crossing thread and FFI boundaries.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct ExecReport {
    pub event_ts: TimestampNs, // offset 0..8
    pub engine_ts: TimestampNs, // offset 8..16
    pub seq_num: SequenceNum,   // offset 16..24
    pub order_id: OrderId,      // offset 24..32
    pub exec_price: Price,      // offset 32..40
    pub exec_qty: Qty,          // offset 40..48
    pub leaves_qty: Qty,        // offset 48..56
    pub symbol_id: SymbolId,    // offset 56..60
    pub side: Side,             // offset 60..61
    pub status: ExecStatus,     // offset 61..62
    pub _pad: [u8; 2],          // offset 62..64
}

/// Cache-line-aligned Level-1 top-of-book snapshot for cross-thread publication and FFI.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct L1Quote {
    pub ts: TimestampNs,      // offset 0..8
    pub seq_num: SequenceNum, // offset 8..16
    pub bid_price: Price,     // offset 16..24
    pub bid_qty: Qty,         // offset 24..32
    pub ask_price: Price,     // offset 32..40
    pub ask_qty: Qty,         // offset 40..48
    pub symbol_id: SymbolId, // offset 48..52
    pub _pad: [u8; 12],       // offset 52..64
}

// Compile-time ABI & cache-line invariants.
const _: () = {
    use core::mem::{align_of, size_of};

    // Scalar & primitive ABI sizes
    assert!(size_of::<Price>() == 8);
    assert!(align_of::<Price>() == 8);
    assert!(size_of::<Qty>() == 8);
    assert!(align_of::<Qty>() == 8);
    assert!(size_of::<Notional>() == 8);
    assert!(size_of::<Pnl>() == 8);
    assert!(size_of::<OrderId>() == 8);
    assert!(size_of::<SymbolId>() == 4);
    assert!(size_of::<SequenceNum>() == 8);
    assert!(size_of::<TimestampNs>() == 8);
    assert!(size_of::<Side>() == 1);
    assert!(size_of::<OrderAction>() == 1);
    assert!(size_of::<ExecStatus>() == 1);

    // Cache-line boundary structs: strictly 64-byte size and 64-byte alignment
    assert!(size_of::<DeterministicClock>() == 64);
    assert!(align_of::<DeterministicClock>() == 64);
    assert!(size_of::<MarketEvent>() == 64);
    assert!(align_of::<MarketEvent>() == 64);
    assert!(size_of::<ExecReport>() == 64);
    assert!(align_of::<ExecReport>() == 64);
    assert!(size_of::<L1Quote>() == 64);
    assert!(align_of::<L1Quote>() == 64);
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};

    #[test]
    fn fixed_point_construction_and_sign_guards() {
        let p = Price::from_parts(42_500, 12_500_000).unwrap();
        assert_eq!(p.raw(), 4_250_012_500_000);

        let neg_sub_unit = Price::from_parts(0, -25_000_000).unwrap();
        assert_eq!(neg_sub_unit.raw(), -25_000_000);

        let neg_full = Price::from_parts(-1, -25_000_000).unwrap();
        assert_eq!(neg_full.raw(), -125_000_000);

        // Mixed signs and out-of-range fractional parts must be rejected.
        assert_eq!(Price::from_parts(-1, 25_000_000), None);
        assert_eq!(Price::from_parts(1, -25_000_000), None);
        assert_eq!(Price::from_parts(1, SCALE_FACTOR), None);
        assert_eq!(Price::from_parts(1, -SCALE_FACTOR), None);
    }

    #[test]
    fn notional_uses_i128_intermediate_without_premature_overflow() {
        // 100,000.00 * 10,000.00 = 1,000,000,000.00
        // Raw product: 10^13 * 10^12 = 10^25 (exceeds i64::MAX ~ 9.22e18),
        // but rescaled by 10^8 equals 10^17 (fits cleanly in i64).
        let price = Price::from_whole(100_000).unwrap();
        let qty = Qty::from_whole(10_000).unwrap();

        let expected = Notional::from_whole(1_000_000_000).unwrap();
        assert_eq!(price.checked_notional(qty), Some(expected));
        assert_eq!(price.saturating_notional(qty), expected);
    }

    #[test]
    fn notional_overflow_checked_and_saturating() {
        let two = Qty::from_whole(2).unwrap();

        assert_eq!(Price::MAX.checked_notional(two), None);
        assert_eq!(Price::MAX.saturating_notional(two),
Notional::MAX);

        assert_eq!(Price::MIN.checked_notional(two), None);
        assert_eq!(Price::MIN.saturating_notional(two),
Notional::MIN);

        // Extreme negative * extreme negative -> positive saturation
        assert_eq!(Price::MIN.checked_notional(Qty::MIN), None);
        assert_eq!(Price::MIN.saturating_notional(Qty::MIN),
Notional::MAX);
    }

    #[test]
    fn pnl_long_short_and_extreme_spread_overflow() {
        let entry = Price::from_parts(100, 50_000_000).unwrap(); // 100.50
        let exit = Price::from_parts(102, 75_000_000).unwrap(); // 102.75
        let qty = Qty::from_whole(4).unwrap();

        // Long profit: +2.25 * 4 = +9.00
        let long_pnl = Price::checked_pnl(entry, exit, qty,
Side::Bid).unwrap();
        assert_eq!(long_pnl, Pnl::from_whole(9).unwrap());

        // Short loss: -2.25 * 4 = -9.00
        let short_pnl = Price::checked_pnl(entry, exit, qty,
Side::Ask).unwrap();
        assert_eq!(short_pnl, Pnl::from_whole(-9).unwrap());

        // Widened subtraction avoids i64 overflow on (MAX - MIN), then saturates on downcast.
        let one = Qty::from_whole(1).unwrap();
        assert_eq!(
             Price::checked_pnl(Price::MIN, Price::MAX, one,
Side::Bid),
             None
        );
        assert_eq!(
             Price::saturating_pnl(Price::MIN, Price::MAX, one,
Side::Bid),
             Pnl::MAX
        );
        assert_eq!(
             Price::saturating_pnl(Price::MIN, Price::MAX, one,
Side::Ask),
             Pnl::MIN
        );
    }

    #[test]
    fn deterministic_clock_monotonicity_and_clamping() {
        let mut clock = DeterministicClock::new();
        assert_eq!(clock.now(), TimestampNs(0));
        assert_eq!(clock.tick_count(), 0);

        // First packet initializes start_ns and current_ns.
        assert_eq!(clock.advance(TimestampNs(1_000)), Ok(0));
        assert_eq!(clock.start_time(), TimestampNs(1_000));
        assert_eq!(clock.now(), TimestampNs(1_000));

        // Same-nanosecond burst packet is valid with 0 delta.
        assert_eq!(clock.advance(TimestampNs(1_000)), Ok(0));
        assert_eq!(clock.tick_count(), 2);

        // Forward step.
        assert_eq!(clock.advance(TimestampNs(1_350)), Ok(350));
        assert_eq!(clock.elapsed_since_start(), 350);

        // Backward packet rejected without mutating clock state.
        assert_eq!(
             clock.advance(TimestampNs(1_200)),
             Err(ClockError::NonMonotonic {
                 current: TimestampNs(1_350),
                 received: TimestampNs(1_200),
             })
        );
        assert_eq!(clock.now(), TimestampNs(1_350));
         assert_eq!(clock.tick_count(), 3);

         // Clamped advance absorbs skew without regressing time.
         assert_eq!(clock.advance_clamped(TimestampNs(1_100)), 0);
         assert_eq!(clock.now(), TimestampNs(1_350));
         assert_eq!(clock.advance_clamped(TimestampNs(1_500)), 150);
         assert_eq!(clock.now(), TimestampNs(1_500));

         clock.reset();
         assert_eq!(clock.now(), TimestampNs(0));
         assert_eq!(clock.tick_count(), 0);
    }

    #[test]
    fn cache_line_layout_and_array_stride_invariants() {
        assert_eq!(size_of::<MarketEvent>(), 64);
        assert_eq!(align_of::<MarketEvent>(), 64);
        assert_eq!(size_of::<ExecReport>(), 64);
        assert_eq!(align_of::<ExecReport>(), 64);
        assert_eq!(size_of::<L1Quote>(), 64);
        assert_eq!(align_of::<L1Quote>(), 64);
        assert_eq!(size_of::<DeterministicClock>(), 64);
        assert_eq!(align_of::<DeterministicClock>(), 64);

         assert_eq!(Side::Bid as u8, 0);
         assert_eq!(Side::Ask as u8, 1);
         assert_eq!(Side::from_u8(0), Some(Side::Bid));
         assert_eq!(Side::from_u8(1), Some(Side::Ask));
         assert_eq!(Side::from_u8(2), None);

         let batch = [
             MarketEvent::new(
                 TimestampNs(1),
                 TimestampNs(2),
                 SequenceNum(1),
                 OrderId(10),
                 Price::from_whole(100).unwrap(),
                 Qty::from_whole(5).unwrap(),
                 SymbolId(1),
                 Side::Bid,
                 OrderAction::New,
                 0,
             ),
             MarketEvent::new(
                 TimestampNs(3),
                 TimestampNs(4),
                 SequenceNum(2),
                 OrderId(11),
                      Price::from_whole(101).unwrap(),
                      Qty::from_whole(5).unwrap(),
                      SymbolId(1),
                      Side::Ask,
                      OrderAction::New,
                      0,
                ),
          ];

          let p0 = (&batch[0] as *const MarketEvent) as usize;
          let p1 = (&batch[1] as *const MarketEvent) as usize;
          assert_eq!(p0 % 64, 0);
          assert_eq!(p1 - p0, 64);
     }
}
