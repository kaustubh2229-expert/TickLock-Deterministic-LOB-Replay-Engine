#include "lob_abi.hpp"

#include <limits>

// MSVC does not provide __int128, so use the scalar fallback on Windows.
// The Rust layer still performs the same runtime dispatch and ABI call.
extern "C" lob::VwapScanResult avx512_scan_levels_and_vwap(
    const lob::PriceLevel* levels,
    std::size_t num_levels,
    std::int64_t* out_cum_depth) noexcept {
    lob::VwapScanResult result{};
    if (levels == nullptr || num_levels == 0) {
        return result;
    }

    long double total_qty = 0;
    long double total_notional = 0;
    for (std::size_t i = 0; i < num_levels; ++i) {
        total_qty += static_cast<long double>(levels[i].total_qty);
        total_notional += static_cast<long double>(levels[i].price) *
                          static_cast<long double>(levels[i].total_qty);
        if (out_cum_depth != nullptr) {
            out_cum_depth[i] = static_cast<std::int64_t>(total_qty);
        }
    }

    result.cumulative_qty = static_cast<std::int64_t>(total_qty);
    result.vwap_price = total_qty == 0
                            ? 0
                            : static_cast<std::int64_t>(total_notional / total_qty);
    result.levels_scanned = static_cast<std::uint32_t>(num_levels);
    result.used_avx512 = 0;
    return result;
}
