#![deny(unsafe_op_in_unsafe_fn)]

use core::mem::{align_of, size_of};
use core_types::{ExecReport, L1Quote, MarketEvent, Notional, Price, Qty, Side};

/// Sentinel index for empty intrusive pointers inside `PriceLevel` and `OrderNode`.
pub const NO_INDEX: u32 = u32::MAX;

/// Cache-line-aligned (`64B`) L3 price level mirrored bit-for-bit in `lob_abi.hpp`.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PriceLevel {
    pub price: Price,     // offset 0..8    (10^-8 fixed-point)
    pub total_qty: Qty,   // offset 8..16 (10^-8 fixed-point)
    pub order_count: u32, // offset 16..20
    pub head_order: u32,  // offset 20..24
    pub tail_order: u32,  // offset 24..28
    pub slab_idx: u32,    // offset 28..32
    pub sorted_pos: u32,  // offset 32..36
    pub side: u8,         // offset 36..37 (0 = Bid, 1 = Ask)
    pub _pad: [u8; 27],   // offset 37..64
}

impl Default for PriceLevel {
    #[inline]
    fn default() -> Self {
        Self {
            price: Price::ZERO,
            total_qty: Qty::ZERO,
            order_count: 0,
            head_order: NO_INDEX,
            tail_order: NO_INDEX,
            slab_idx: NO_INDEX,
            sorted_pos: NO_INDEX,
            side: Side::Bid as u8,
            _pad: [0u8; 27],
        }
    }
}

impl PriceLevel {
    #[inline]
    #[must_use]
    pub const fn new(price: Price, side: Side, slab_idx: u32, sorted_pos: u32) -> Self {
        Self {
            price,
            total_qty: Qty::ZERO,
            order_count: 0,
            head_order: NO_INDEX,
            tail_order: NO_INDEX,
            slab_idx,
            sorted_pos,
            side: side as u8,
            _pad: [0u8; 27],
        }
    }
}

/// Cache-line-aligned (`64B`) output of `avx512_scan_levels_and_vwap` / scalar fallback.
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct VwapScanResult {
    pub cumulative_qty: Qty,
    pub vwap_price: Price,
    pub total_notional_lo: u64,
    pub total_notional_hi: i64,
    pub levels_scanned: u32,
    pub used_avx512: u8,
    pub overflowed: u8,
    pub _pad: [u8; 26],
}

impl VwapScanResult {
    /// Reconstructs the exact 128-bit `sum(price_raw * qty_raw)` (at `10^-16` scale).
    #[inline]
    #[must_use]
    pub const fn total_notional_i128(&self) -> i128 {
        ((self.total_notional_hi as i128) << 64) | (self.total_notional_lo as i128)
    }
}

const _: () = {
    assert!(size_of::<PriceLevel>() == 64);
    assert!(align_of::<PriceLevel>() == 64);
    assert!(size_of::<VwapScanResult>() == 64);
    assert!(align_of::<VwapScanResult>() == 64);
};

mod ffi {
    use super::{PriceLevel, VwapScanResult};
    use core_types::MarketEvent;

    extern "C" {
        pub fn lob_kernel_verify_abi(
            event_size: usize,
            report_size: usize,
            quote_size: usize,
            level_size: usize,
            vwap_size: usize,
        ) -> i32;

        pub fn lob_kernel_batch_notional_sat(
            events: *const MarketEvent,
            len: usize,
            out_notionals: *mut i64,
        ) -> usize;

        pub fn avx512_scan_levels_and_vwap(
            levels: *const PriceLevel,
            num_levels: usize,
            out_cum_depth: *mut i64,
        ) -> VwapScanResult;
        pub fn avx2_scan_levels_and_vwap(
            levels: *const PriceLevel,
            num_levels: usize,
            out_cum_depth: *mut i64,
        ) -> VwapScanResult;
        pub fn neon_scan_levels_and_vwap(
            levels: *const PriceLevel,
            num_levels: usize,
            out_cum_depth: *mut i64,
        ) -> VwapScanResult;
    }
}

/// Validates at runtime that the C++20 static library was compiled with identical ABI sizes.
#[must_use]
pub fn verify_abi() -> bool {
    // SAFETY: Pure size comparison in C++20 with no pointer dereferences.
    let rc = unsafe {
        ffi::lob_kernel_verify_abi(
            size_of::<MarketEvent>(),
            size_of::<ExecReport>(),
            size_of::<L1Quote>(),
            size_of::<PriceLevel>(),
            size_of::<VwapScanResult>(),
        )
    };
    rc == 1
}

/// Safe wrapper invoking the C++20 batch notional kernel.
pub fn batch_notional_sat(events: &[MarketEvent], out: &mut [Notional]) -> usize {
    assert!(
        out.len() >= events.len(),
        "output slice length ({}) smaller than input batch ({})",
        out.len(),
        events.len()
    );
    if events.is_empty() {
        return 0;
    }

    // SAFETY: `MarketEvent` matches `lob::MarketEvent`; `Notional` is `#[repr(transparent)]` over `i64`.
    unsafe {
        ffi::lob_kernel_batch_notional_sat(
            events.as_ptr(),
            events.len(),
            out.as_mut_ptr().cast::<i64>(),
        )
    }
}

/// Returns `true` if the host CPU supports AVX-512F and AVX-512BW at runtime.
#[inline]
#[must_use]
pub fn has_avx512_support() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::is_x86_feature_detected!("avx512f") && std::is_x86_feature_detected!("avx512bw")
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        false
    }
}

#[inline]
#[must_use]
pub fn has_avx2_support() -> bool {
    #[cfg(all(target_arch = "x86_64", not(target_env = "msvc")))]
    {
        std::is_x86_feature_detected!("avx2")
    }
    #[cfg(any(not(target_arch = "x86_64"), target_env = "msvc"))]
    {
        false
    }
}

#[inline]
#[must_use]
pub const fn has_neon_support() -> bool {
    cfg!(target_arch = "aarch64")
}

/// Bit-exact scalar Rust fallback for sweeping contiguous `PriceLevel` arrays to compute
/// cumulative depth and fixed-point VWAP (zero floats, zero heap).
#[inline]
pub fn scan_levels_and_vwap_scalar(
    levels: &[PriceLevel],
    mut out_cum_depth: Option<&mut [Qty]>,
) -> VwapScanResult {
    if let Some(ref out) = out_cum_depth {
        assert!(
            out.len() >= levels.len(),
            "out_cum_depth len ({}) < levels len ({})",
            out.len(),
            levels.len()
        );
    }

    let mut total_qty: i128 = 0;
    let mut total_notional: i128 = 0;

    for (idx, lvl) in levels.iter().enumerate() {
        let p = lvl.price.raw() as i128;
        let q = lvl.total_qty.raw() as i128;
        total_qty += q;
        total_notional += p * q;
        if let Some(ref mut out) = out_cum_depth {
            out[idx] = Qty::from_raw(total_qty as i64);
        }
    }

    let mut overflowed = 0u8;
    let clamp = |v: i128, ov: &mut u8| -> i64 {
        if v > i64::MAX as i128 {
            *ov = 1;
            i64::MAX
        } else if v < i64::MIN as i128 {
            *ov = 1;
            i64::MIN
        } else {
            v as i64
        }
    };

    let cum_qty = Qty::from_raw(clamp(total_qty, &mut overflowed));
    let vwap = if total_qty != 0 {
        Price::from_raw(clamp(total_notional / total_qty, &mut overflowed))
    } else {
        Price::ZERO
    };

    VwapScanResult {
        cumulative_qty: cum_qty,
        vwap_price: vwap,
        total_notional_lo: total_notional as u64,
        total_notional_hi: (total_notional >> 64) as i64,
        levels_scanned: levels.len() as u32,
        used_avx512: 0,
        overflowed,
        _pad: [0u8; 26],
    }
}

/// Sweeps contiguous `PriceLevel` arrays to compute cumulative depth and fixed-point VWAP.
/// Automatically dispatches to C++20 `avx512_scan_levels_and_vwap` when AVX-512F + AVX-512BW are
/// present on the host CPU, and falls back to bit-exact scalar Rust otherwise.
#[inline]
pub fn scan_levels_and_vwap(
    levels: &[PriceLevel],
    out_cum_depth: Option<&mut [Qty]>,
) -> VwapScanResult {
    if let Some(ref out) = out_cum_depth {
        assert!(
            out.len() >= levels.len(),
            "out_cum_depth len ({}) < levels len ({})",
            out.len(),
            levels.len()
        );
    }

    if has_avx512_support() {
        let out_ptr = match out_cum_depth {
            Some(out) => out.as_mut_ptr().cast::<i64>(),
            None => core::ptr::null_mut(),
        };
        // SAFETY:
        // - Runtime CPUID confirmed AVX-512F + AVX-512BW support.
        // - `levels` is a valid contiguous slice of 64-byte aligned `PriceLevel` matching `lob::PriceLevel`.
        // - `out_ptr` is either null or valid for `levels.len()` `i64` writes (`Qty` is transparent over `i64`).
        unsafe { ffi::avx512_scan_levels_and_vwap(levels.as_ptr(), levels.len(), out_ptr) }
    } else if has_avx2_support() {
        let out_ptr = match out_cum_depth {
            Some(out) => out.as_mut_ptr().cast::<i64>(),
            None => core::ptr::null_mut(),
        };
        // SAFETY: `levels` and optional output are validated slices; AVX2 dispatch is runtime checked.
        unsafe { ffi::avx2_scan_levels_and_vwap(levels.as_ptr(), levels.len(), out_ptr) }
    } else if has_neon_support() {
        let out_ptr = match out_cum_depth {
            Some(out) => out.as_mut_ptr().cast::<i64>(),
            None => core::ptr::null_mut(),
        };
        // SAFETY: `levels` and optional output are validated slices; AArch64 is NEON-capable.
        unsafe { ffi::neon_scan_levels_and_vwap(levels.as_ptr(), levels.len(), out_ptr) }
    } else {
        scan_levels_and_vwap_scalar(levels, out_cum_depth)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn abi_and_vwap_scalar_vs_dispatch_parity() {
        assert!(verify_abi(), "Rust/C++20 ABI mismatch detected");

        let mut levels = [PriceLevel::default(); 25];
        for (i, lvl) in levels.iter_mut().enumerate() {
            lvl.price = Price::from_parts(100 + i as i64, (i as i64) * 1_250_000).unwrap();
            lvl.total_qty = Qty::from_parts(10 + (i as i64) * 3, 50_000_000).unwrap();
            lvl.order_count = (i + 1) as u32;
        }

        for n in [0usize, 1, 7, 8, 9, 15, 16, 17, 25] {
            let mut depth_dispatch = [Qty::ZERO; 25];
            let mut depth_scalar = [Qty::ZERO; 25];

            let r_dispatch = scan_levels_and_vwap(&levels[..n], Some(&mut depth_dispatch[..n]));
            let r_scalar = scan_levels_and_vwap_scalar(&levels[..n], Some(&mut depth_scalar[..n]));

            assert_eq!(r_dispatch.cumulative_qty, r_scalar.cumulative_qty);
            assert_eq!(r_dispatch.vwap_price, r_scalar.vwap_price);
            assert_eq!(
                r_dispatch.total_notional_i128(),
                r_scalar.total_notional_i128()
            );
            assert_eq!(r_dispatch.levels_scanned, r_scalar.levels_scanned);
            assert_eq!(r_dispatch.overflowed, r_scalar.overflowed);
            assert_eq!(&depth_dispatch[..n], &depth_scalar[..n]);
        }
    }
}
