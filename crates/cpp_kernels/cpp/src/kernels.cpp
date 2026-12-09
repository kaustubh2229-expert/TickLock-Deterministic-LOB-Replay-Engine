#include "lob_abi.hpp"

#include <limits>

namespace {

inline std::int64_t mul_div_1e8_sat(std::int64_t price, std::int64_t
qty) noexcept {
#if defined(__SIZEOF_INT128__)
    const __int128 prod = static_cast<__int128>(price) *
static_cast<__int128>(qty);
    const __int128 scaled = prod /
static_cast<__int128>(lob::kScaleFactor);
    if (scaled >
static_cast<__int128>(std::numeric_limits<std::int64_t>::max())) {
        return std::numeric_limits<std::int64_t>::max();
    }
    if (scaled <
static_cast<__int128>(std::numeric_limits<std::int64_t>::min())) {
        return std::numeric_limits<std::int64_t>::min();
    }
    return static_cast<std::int64_t>(scaled);
#else
    // Portable 64x64 -> 128-bit multiply & divide by 10^8 for toolchains without __int128 (e.g., MSVC).
    const bool neg = (price < 0) ^ (qty < 0);
    const std::uint64_t ua =
        price < 0 ? (0ULL - static_cast<std::uint64_t>(price)) :
static_cast<std::uint64_t>(price);
    const std::uint64_t ub =
        qty < 0 ? (0ULL - static_cast<std::uint64_t>(qty)) :
static_cast<std::uint64_t>(qty);

    const std::uint64_t a_lo = ua & 0xFFFF'FFFFULL;
    const std::uint64_t a_hi = ua >> 32;
    const std::uint64_t b_lo = ub & 0xFFFF'FFFFULL;
    const std::uint64_t b_hi = ub >> 32;

    const std::uint64_t p0 = a_lo * b_lo;
    const std::uint64_t p1 = a_lo * b_hi;
    const std::uint64_t p2 = a_hi * b_lo;
    const std::uint64_t p3 = a_hi * b_hi;

    const std::uint64_t mid = (p0 >> 32) + (p1 & 0xFFFF'FFFFULL) + (p2
& 0xFFFF'FFFFULL);
    const std::uint64_t lo = (p0 & 0xFFFF'FFFFULL) | (mid << 32);
    const std::uint64_t hi = p3 + (p1 >> 32) + (p2 >> 32) + (mid >>
32);

    // Short division of (hi, lo) by 10^8 (< 2^27) across four 32-bit limbs.
    constexpr std::uint64_t kDiv =
static_cast<std::uint64_t>(lob::kScaleFactor);
    const std::uint32_t limbs[4] = {
        static_cast<std::uint32_t>(hi >> 32),
        static_cast<std::uint32_t>(hi & 0xFFFF'FFFFULL),
        static_cast<std::uint32_t>(lo >> 32),
        static_cast<std::uint32_t>(lo & 0xFFFF'FFFFULL),
    };

    std::uint64_t rem = 0;
    std::uint32_t q[4] = {0, 0, 0, 0};
    for (int i = 0; i < 4; ++i) {
        const std::uint64_t cur = (rem << 32) | limbs[i];
        q[i] = static_cast<std::uint32_t>(cur / kDiv);
        rem = cur % kDiv;
    }

    if (q[0] != 0 || q[1] != 0) {
        return neg ? std::numeric_limits<std::int64_t>::min()
                   : std::numeric_limits<std::int64_t>::max();
    }

    const std::uint64_t mag = (static_cast<std::uint64_t>(q[2]) << 32)
| q[3];
    if (!neg) {
         constexpr std::uint64_t kMaxPos =

static_cast<std::uint64_t>(std::numeric_limits<std::int64_t>::max());
        return mag >= kMaxPos ?
std::numeric_limits<std::int64_t>::max()
                              : static_cast<std::int64_t>(mag);
    } else {
        constexpr std::uint64_t kMaxNegMag =

static_cast<std::uint64_t>(std::numeric_limits<std::int64_t>::max()) +
1ULL;
        if (mag >= kMaxNegMag) {
            return std::numeric_limits<std::int64_t>::min();
        }
        return static_cast<std::int64_t>(0ULL - mag);
    }
#endif
}

} // namespace

extern "C" {

std::int32_t lob_kernel_verify_abi(
     std::size_t event_size,
     std::size_t report_size,
     std::size_t quote_size,
     std::size_t level_size,
     std::size_t vwap_size) noexcept {
     const bool ok = (event_size == sizeof(lob::MarketEvent)) &&
                          (report_size == sizeof(lob::ExecReport)) &&
                          (quote_size == sizeof(lob::L1Quote)) &&
                          (level_size == sizeof(lob::PriceLevel)) &&
                          (vwap_size == sizeof(lob::VwapScanResult));
     return ok ? 1 : 0;
}

std::size_t lob_kernel_batch_notional_sat(
    const lob::MarketEvent* events,
    std::size_t len,
    std::int64_t* out_notionals) noexcept {
    if (events == nullptr || out_notionals == nullptr) {
        return 0;
    }
    for (std::size_t i = 0; i < len; ++i) {
        out_notionals[i] = mul_div_1e8_sat(events[i].price,
events[i].qty);
    }
    return len;
}

} // extern "C"
