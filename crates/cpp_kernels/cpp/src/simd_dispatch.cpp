#include "lob_abi.hpp"

#include <limits>

#if defined(__AVX2__) || defined(_M_AVX2)
#include <immintrin.h>
#endif

#if defined(__aarch64__)
#include <arm_neon.h>
#endif

namespace {
lob::VwapScanResult scan_scalar(const lob::PriceLevel* levels, std::size_t count,
                                std::int64_t* out_depth) noexcept {
    lob::VwapScanResult result{};
#if defined(_MSC_VER)
    long double quantity = 0;
    long double notional = 0;
    for (std::size_t i = 0; i < count; ++i) {
        quantity += static_cast<long double>(levels[i].total_qty);
        notional += static_cast<long double>(levels[i].price) * static_cast<long double>(levels[i].total_qty);
        if (out_depth) out_depth[i] = static_cast<std::int64_t>(quantity);
    }
    result.cumulative_qty = static_cast<std::int64_t>(quantity);
    result.vwap_price = quantity == 0 ? 0 : static_cast<std::int64_t>(notional / quantity);
#else
    __int128 quantity = 0;
    __int128 notional = 0;
    for (std::size_t i = 0; i < count; ++i) {
        quantity += static_cast<__int128>(levels[i].total_qty);
        notional += static_cast<__int128>(levels[i].price) * static_cast<__int128>(levels[i].total_qty);
        if (out_depth) out_depth[i] = static_cast<std::int64_t>(quantity);
    }
    result.cumulative_qty = quantity > std::numeric_limits<std::int64_t>::max() ? std::numeric_limits<std::int64_t>::max() : static_cast<std::int64_t>(quantity);
    result.vwap_price = quantity == 0 ? 0 : static_cast<std::int64_t>(notional / quantity);
    result.total_notional_lo = static_cast<std::uint64_t>(notional);
    result.total_notional_hi = static_cast<std::int64_t>(notional >> 64);
#endif
    result.levels_scanned = static_cast<std::uint32_t>(count);
    result.used_avx512 = 0;
    return result;
}
}

extern "C" lob::VwapScanResult avx2_scan_levels_and_vwap(
    const lob::PriceLevel* levels, std::size_t count, std::int64_t* out_depth) noexcept {
    if (levels == nullptr) return lob::VwapScanResult{};
#if defined(__AVX2__) || defined(_M_AVX2)
    // PriceLevel records are cache-line separated, so gather the four total-quantity fields
    // with AVX2 and use the exact scalar accumulator for the 128-bit notional contract.
    if (out_depth != nullptr) {
        std::size_t i = 0;
        std::int64_t running = 0;
        alignas(32) std::int64_t gathered[4];
        for (; i + 4 <= count; i += 4) {
            const auto* base = reinterpret_cast<const long long*>(levels + i);
            const __m256i offsets = _mm256_set_epi64x(3 * 64 + 8, 2 * 64 + 8, 64 + 8, 8);
            const __m256i quantities = _mm256_i64gather_epi64(base, offsets, 1);
            _mm256_store_si256(reinterpret_cast<__m256i*>(gathered), quantities);
            for (int lane = 0; lane < 4; ++lane) {
                running = running > std::numeric_limits<std::int64_t>::max() - gathered[lane]
                    ? std::numeric_limits<std::int64_t>::max()
                    : running + gathered[lane];
                out_depth[i + static_cast<std::size_t>(lane)] = running;
            }
        }
        for (; i < count; ++i) {
            running = running > std::numeric_limits<std::int64_t>::max() - levels[i].total_qty
                ? std::numeric_limits<std::int64_t>::max()
                : running + levels[i].total_qty;
            out_depth[i] = running;
        }
    }
#endif
    return scan_scalar(levels, count, nullptr);
}

extern "C" lob::VwapScanResult neon_scan_levels_and_vwap(
    const lob::PriceLevel* levels, std::size_t count, std::int64_t* out_depth) noexcept {
    if (levels == nullptr) return lob::VwapScanResult{};
#if defined(__aarch64__)
    if (out_depth != nullptr) {
        std::size_t i = 0;
        std::int64_t running = 0;
        for (; i + 2 <= count; i += 2) {
            const std::int64_t quantities[2] = {
                levels[i].total_qty,
                levels[i + 1].total_qty,
            };
            const int64x2_t vector = vld1q_s64(quantities);
            std::int64_t lanes[2];
            vst1q_s64(lanes, vector);
            for (int lane = 0; lane < 2; ++lane) {
                running = running > std::numeric_limits<std::int64_t>::max() - lanes[lane]
                    ? std::numeric_limits<std::int64_t>::max()
                    : running + lanes[lane];
                out_depth[i + static_cast<std::size_t>(lane)] = running;
            }
        }
        for (; i < count; ++i) {
            running = running > std::numeric_limits<std::int64_t>::max() - levels[i].total_qty
                ? std::numeric_limits<std::int64_t>::max()
                : running + levels[i].total_qty;
            out_depth[i] = running;
        }
    }
#endif
    return scan_scalar(levels, count, nullptr);
}
