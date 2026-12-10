use core_types::SCALE_FACTOR_I128;

/// Internal `10^-12` scale used inside `exp_1e8` to keep rounding error below 1 ULP at `10^-8`.
const SCALE_1E12: i128 = 1_000_000_000_000;
/// `ln(2) * 10^12` rounded to nearest integer.
const LN2_1E12: i128 = 693_147_180_560;
/// Upper clamp for `exp_1e8`: `exp(24.0) * 10^8 ≈ 2.648e18 < i64::MAX (9.223e18)`.
const EXP_MAX_INPUT_1E8: i64 = 2_400_000_000;
/// Lower clamp for `exp_1e8`: `exp(-20.0) * 10^8 ≈ 0.206 < 1`.
const EXP_MIN_INPUT_1E8: i64 = -2_000_000_000;

#[inline(always)]
const fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Deterministic 256-bit `xoshiro256**` PRNG (`Xoroshiro256StarStar`) seeded explicitly.
/// Period `2^256 - 1`, zero heap allocations, zero OS entropy.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct Xoroshiro256StarStar {
    s: [u64; 4],
}

impl Xoroshiro256StarStar {
    /// Seeds all 256 state bits deterministically from an explicit 64-bit seed via SplitMix64.
    #[must_use]
    pub const fn from_seed(seed: u64) -> Self {
        let mut sm = seed;
        let s0 = splitmix64(&mut sm);
        let s1 = splitmix64(&mut sm);
        let s2 = splitmix64(&mut sm);
        let s3 = splitmix64(&mut sm);
        // Defensive non-zero guard (SplitMix64 never produces 4 consecutive zeros, but keep invariant explicit).
        if (s0 | s1 | s2 | s3) == 0 {
            Self {
                s: [
                    1,
                    0x9E37_79B9_7F4A_7C15,
                    0xBF58_476D_1CE4_E5B9,
                    0x94D0_49BB_1331_11EB,
                ],
            }
        } else {
            Self {
                s: [s0, s1, s2, s3],
            }
        }
    }

    /// Generates the next 64-bit pseudorandom word.
    #[inline(always)]
    pub fn next_u64(&mut self) -> u64 {
        let result = self.s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = self.s[1] << 17;

        self.s[2] ^= self.s[0];
        self.s[3] ^= self.s[1];
        self.s[1] ^= self.s[2];
        self.s[0] ^= self.s[3];
        self.s[2] ^= t;
        self.s[3] = self.s[3].rotate_left(45);

        result
    }

    /// Unbiased bounded integer in `[0, bound)` using Lemire's nearly-divisionless multiply-high method.
    #[inline]
    pub fn next_bounded(&mut self, bound: u64) -> u64 {
        if bound <= 1 {
            return 0;
        }
        let threshold = bound.wrapping_neg() % bound;
        loop {
            let r = self.next_u64();
            let wide = (r as u128) * (bound as u128);
            let low = wide as u64;
            if low >= threshold {
                return (wide >> 64) as u64;
            }
        }
    }

    /// Samples an approximate standard normal variate `Z ~ N(0, 1)` at `10^-8` fixed-point scale
    /// via Irwin-Hall(12): exact mean `0`, exact variance `1`, support `[-6.0, +6.0]`, zero floats.
    #[inline]
    pub fn next_std_normal_1e8(&mut self) -> i64 {
        // Draw 6 u64 words -> 12 independent u32 uniform samples in [0, 2^32).
        let mut sum_u32: u64 = 0;
        for _ in 0..6 {
            let w = self.next_u64();
            sum_u32 += w & 0xFFFF_FFFF;
            sum_u32 += w >> 32;
        }
        // Convert sum in [0, 12 * 2^32) to 10^-8 fixed-point and subtract 6.0 (600_000_000).
        let scaled = (((sum_u32 as u128) * (SCALE_FACTOR_I128 as u128)) >> 32) as i64;
        scaled - 600_000_000
    }

    /// Returns the raw 256-bit state for deterministic checkpointing / auditing.
    #[inline]
    #[must_use]
    pub const fn state(&self) -> [u64; 4] {
        self.s
    }
}

/// Exact integer floor square root across the full `u128` domain (zero floats, zero overflow).
#[inline]
#[must_use]
pub const fn isqrt_u128(n: u128) -> u128 {
    if n < 2 {
        return n;
    }
    let shift = (128 - n.leading_zeros()).div_ceil(2);
    let mut x = 1u128 << shift;
    loop {
        let next = (x + n / x) >> 1;
        if next >= x {
            return x;
        }
        x = next;
    }
}

/// Fixed-point square root at `10^-8` scale: `sqrt(x_1e8 / 10^8) * 10^8`.
/// Returns `0` for non-positive inputs.
#[inline]
#[must_use]
pub const fn sqrt_1e8(x_1e8: i64) -> i64 {
    if x_1e8 <= 0 {
        return 0;
    }
    let wide = (x_1e8 as u128) * (SCALE_FACTOR_I128 as u128);
    isqrt_u128(wide) as i64
}

/// Fixed-point exponential at `10^-8` scale: `exp(x_1e8 / 10^8) * 10^8`.
/// Uses `x = k * ln(2) + r` range reduction (`|r| <= ln(2)/2`) and an 8th-order Taylor series
/// evaluated at `10^-12` internal precision, achieving <= 1 ULP accuracy with zero floats.
#[inline]
#[must_use]
pub const fn exp_1e8(x_1e8: i64) -> i64 {
    if x_1e8 == 0 {
        return SCALE_FACTOR_I128 as i64;
    }
    if x_1e8 <= EXP_MIN_INPUT_1E8 {
        return 0;
    }
    if x_1e8 >= EXP_MAX_INPUT_1E8 {
        return i64::MAX;
    }

    let x12 = (x_1e8 as i128) * 10_000;
    let k = if x12 >= 0 {
        (x12 + (LN2_1E12 / 2)) / LN2_1E12
    } else {
        (x12 - (LN2_1E12 / 2)) / LN2_1E12
    };
    let r = x12 - k * LN2_1E12;

    // 8th-order polynomial on |r| <= 0.346574 (truncation error < 2e-10).
    let mut sum = SCALE_1E12;
    let mut term = SCALE_1E12;
    let mut n: i128 = 1;
    while n <= 8 {
        term = (term * r) / (n * SCALE_1E12);
        sum += term;
        n += 1;
    }

    let shifted = if k >= 0 {
        sum << (k as u32)
    } else {
        let neg_k = (-k) as u32;
        if neg_k >= 64 {
            0
        } else {
            sum >> neg_k
        }
    };

    let rounded = (shifted + 5_000) / 10_000;
    if rounded > i64::MAX as i128 {
        i64::MAX
    } else if rounded < 0 {
        0
    } else {
        rounded as i64
    }
}
