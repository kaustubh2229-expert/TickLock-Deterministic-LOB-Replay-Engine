#include "lob_abi.hpp"

#include <limits>

#if defined(__AVX512F__) && defined(__AVX512BW__)
#include <immintrin.h>
#endif

namespace {

inline std::int64_t clamp_i128_to_i64(__int128 v, bool& overflowed)
noexcept {
     constexpr __int128 kMax =
static_cast<__int128>(std::numeric_limits<std::int64_t>::max());
     constexpr __int128 kMin =
static_cast<__int128>(std::numeric_limits<std::int64_t>::min());
     if (v > kMax) {
          overflowed = true;
          return std::numeric_limits<std::int64_t>::max();
     }
     if (v < kMin) {
          overflowed = true;
          return std::numeric_limits<std::int64_t>::min();
     }
     return static_cast<std::int64_t>(v);
}

#if defined(__AVX512F__) && defined(__AVX512BW__)

/// Loads [price, total_qty] from 4 contiguous 64-byte PriceLevel structs into one 512-bit vector. inline __m512i load_4_price_qty_pairs(const lob::PriceLevel* p) noexcept {
     const __m128i a0 = _mm_load_si128(reinterpret_cast<const
__m128i*>(&p[0]));
     const __m128i a1 = _mm_load_si128(reinterpret_cast<const
__m128i*>(&p[1]));
     const __m128i a2 = _mm_load_si128(reinterpret_cast<const
__m128i*>(&p[2]));
    const __m128i a3 = _mm_load_si128(reinterpret_cast<const
__m128i*>(&p[3]));

    const __m256i lo =
_mm256_inserti128_si256(_mm256_castsi128_si256(a0), a1, 1);
    const __m256i hi =
_mm256_inserti128_si256(_mm256_castsi128_si256(a2), a3, 1);
    return _mm512_inserti64x4(_mm512_castsi256_si512(lo), hi, 1);
}

/// 8-lane exact signed 64x64 -> 128-bit multiply accumulated into 8-lane (acc_hi, acc_lo). inline void avx512_mac_i64x64_to_i128(
    __m512i v_price,
    __m512i v_qty,
    __m512i& acc_hi,
    __m512i& acc_lo) noexcept {
    const __m512i zero = _mm512_setzero_si512();
    const __m512i ones = _mm512_set1_epi64(1);
    const __m512i all_ones = _mm512_set1_epi64(-1);
    const __m512i mask32 = _mm512_set1_epi64(0xFFFF'FFFFLL);

    // Determine result sign bit per lane and take exact unsigned magnitudes (handles i64::MIN cleanly).
    const __mmask8 neg_mask =
        _mm512_cmplt_epi64_mask(_mm512_xor_si512(v_price, v_qty),
zero);
    const __m512i a = _mm512_abs_epi64(v_price);
    const __m512i b = _mm512_abs_epi64(v_qty);

    const __m512i a_hi = _mm512_srli_epi64(a, 32);
    const __m512i b_hi = _mm512_srli_epi64(b, 32);

    // Four 32x32 -> 64-bit partial products across all 8 lanes.
    const __m512i p0 = _mm512_mul_epu32(a, b);
    const __m512i p1 = _mm512_mul_epu32(a, b_hi);
    const __m512i p2 = _mm512_mul_epu32(a_hi, b);
    const __m512i p3 = _mm512_mul_epu32(a_hi, b_hi);

    const __m512i p0_hi = _mm512_srli_epi64(p0, 32);
    const __m512i p1_lo = _mm512_and_si512(p1, mask32);
    const __m512i p2_lo = _mm512_and_si512(p2, mask32);
    const __m512i mid = _mm512_add_epi64(_mm512_add_epi64(p0_hi,
p1_lo), p2_lo);

    const __m512i u_lo =
        _mm512_or_si512(_mm512_and_si512(p0, mask32),
_mm512_slli_epi64(mid, 32));
    const __m512i u_hi = _mm512_add_epi64(
        _mm512_add_epi64(p3, _mm512_srli_epi64(p1, 32)),
        _mm512_add_epi64(_mm512_srli_epi64(p2, 32),
_mm512_srli_epi64(mid, 32)));

    // Two's complement negate 128-bit product on negative lanes.
    const __m512i lo_neg = _mm512_sub_epi64(zero, u_lo);
    const __mmask8 lo_zero = _mm512_cmpeq_epi64_mask(u_lo, zero);
    const __m512i not_hi = _mm512_xor_si512(u_hi, all_ones);
    const __m512i hi_neg = _mm512_mask_add_epi64(not_hi, lo_zero,
not_hi, ones);

    const __m512i prod_lo = _mm512_mask_mov_epi64(u_lo, neg_mask,
lo_neg);
    const __m512i prod_hi = _mm512_mask_mov_epi64(u_hi, neg_mask,
hi_neg);

    // 128-bit two's complement lane accumulation with unsigned carry propagation.
    const __m512i new_lo = _mm512_add_epi64(acc_lo, prod_lo);
    const __mmask8 carry = _mm512_cmplt_epu64_mask(new_lo, acc_lo);
    acc_hi = _mm512_add_epi64(acc_hi, prod_hi);
    acc_hi = _mm512_mask_add_epi64(acc_hi, carry, acc_hi, ones);
    acc_lo = new_lo;
}

#endif // defined(__AVX512F__) && defined(__AVX512BW__)

} // namespace

extern "C" {

lob::VwapScanResult avx512_scan_levels_and_vwap(
    const lob::PriceLevel* levels,
    std::size_t num_levels,
    std::int64_t* out_cum_depth) noexcept {
    lob::VwapScanResult res{};
    if (levels == nullptr || num_levels == 0) {
#if defined(__AVX512F__) && defined(__AVX512BW__)
        res.used_avx512 = 1;
#else
        res.used_avx512 = 0;
#endif
        return res;
    }

    __int128 total_qty = 0;
    __int128 total_notional = 0;
    std::size_t i = 0;
    bool overflowed = false;

#if defined(__AVX512F__) && defined(__AVX512BW__)
    res.used_avx512 = 1;

    const __m512i idx_p = _mm512_setr_epi64(0, 2, 4, 6, 8, 10, 12,
14);
    const __m512i idx_q = _mm512_setr_epi64(1, 3, 5, 7, 9, 11, 13,
15);
    const __m512i idx_sh1 = _mm512_setr_epi64(0, 0, 1, 2, 3, 4, 5, 6);
    const __m512i idx_sh2 = _mm512_setr_epi64(0, 0, 0, 1, 2, 3, 4, 5);
    const __m512i idx_sh4 = _mm512_setr_epi64(0, 0, 0, 0, 0, 1, 2, 3);

    __m512i acc_lo = _mm512_setzero_si512();
    __m512i acc_hi = _mm512_setzero_si512();
    std::int64_t running_prefix_qty = 0;

    for (; i + 8 <= num_levels; i += 8) {
        const __m512i pairs0 = load_4_price_qty_pairs(&levels[i]);
        const __m512i pairs1 = load_4_price_qty_pairs(&levels[i + 4]);

        const __m512i v_price = _mm512_permutex2var_epi64(pairs0,
idx_p, pairs1);
        const __m512i v_qty = _mm512_permutex2var_epi64(pairs0, idx_q,
pairs1);

        // Exact 8-lane 64x64 -> 128-bit multiply-accumulate for VWAP numerator.
        avx512_mac_i64x64_to_i128(v_price, v_qty, acc_hi, acc_lo);

        // 8-lane AVX-512 inclusive prefix sum (Hillis-Steele 3-stage permute+add).
        __m512i pref = v_qty;
        pref = _mm512_add_epi64(pref,
_mm512_maskz_permutexvar_epi64(0xFE, idx_sh1, pref));
        pref = _mm512_add_epi64(pref,
_mm512_maskz_permutexvar_epi64(0xFC, idx_sh2, pref));
        pref = _mm512_add_epi64(pref,
_mm512_maskz_permutexvar_epi64(0xF0, idx_sh4, pref));

        if (out_cum_depth != nullptr) {
            const __m512i v_run =
_mm512_set1_epi64(running_prefix_qty);
            const __m512i v_out = _mm512_add_epi64(pref, v_run);

_mm512_storeu_si512(reinterpret_cast<void*>(&out_cum_depth[i]),
v_out);
         }

         // Lane 7 of `pref` holds the exact 8-lane sum of `v_qty`.
         alignas(64) std::int64_t pref_lanes[8];
         _mm512_store_si512(reinterpret_cast<void*>(pref_lanes), pref);
         total_qty += static_cast<__int128>(pref_lanes[7]);
         running_prefix_qty = static_cast<std::int64_t>(total_qty);
    }

    // Horizontal reduction of 8-lane 128-bit notional accumulator.
    alignas(64) std::uint64_t lo_lanes[8];
    alignas(64) std::int64_t hi_lanes[8];
    _mm512_store_si512(reinterpret_cast<void*>(lo_lanes), acc_lo);
    _mm512_store_si512(reinterpret_cast<void*>(hi_lanes), acc_hi);

    for (int lane = 0; lane < 8; ++lane) {
         const __int128 lane_val =
             (static_cast<__int128>(hi_lanes[lane]) << 64) |
static_cast<__int128>(lo_lanes[lane]);
         total_notional += lane_val;
    }
#else
    res.used_avx512 = 0;
#endif

    // Scalar tail for remaining < 8 levels (or full loop on non-AVX512 targets).
    for (; i < num_levels; ++i) {
         const __int128 p = static_cast<__int128>(levels[i].price);
         const __int128 q = static_cast<__int128>(levels[i].total_qty);
         total_qty += q;
         total_notional += p * q;
         if (out_cum_depth != nullptr) {
             out_cum_depth[i] = static_cast<std::int64_t>(total_qty);
         }
    }

    res.levels_scanned = static_cast<std::uint32_t>(num_levels);
    res.cumulative_qty = clamp_i128_to_i64(total_qty, overflowed);
    res.total_notional_lo =
static_cast<std::uint64_t>(total_notional);
    res.total_notional_hi = static_cast<std::int64_t>(total_notional
>> 64);

    if (total_qty != 0) {
         // total_notional has scale 10^16, total_qty has scale 10^8 -> quotient has exact scale 10^8.
         const __int128 vwap_1e8 = total_notional / total_qty;
        res.vwap_price = clamp_i128_to_i64(vwap_1e8, overflowed);
    } else {
        res.vwap_price = 0;
    }
    res.overflowed = overflowed ? 1 : 0;
    return res;
}

} // extern "C"
