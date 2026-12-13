#pragma once

#include <cstddef>
#include <cstdint>
#include <type_traits>

namespace lob {

inline constexpr std::int64_t kScaleFactor = 100'000'000LL;
inline constexpr std::uint32_t kNoIndex = 0xFFFF'FFFFU;

struct alignas(64) MarketEvent {
    std::uint64_t exchange_ts;
    std::uint64_t recv_ts;
    std::uint64_t seq_num;
    std::uint64_t order_id;
    std::int64_t price;
    std::int64_t qty;
    std::uint32_t symbol_id;
    std::uint8_t side;
    std::uint8_t action;
    std::uint16_t flags;
    std::uint8_t _pad[8];
};

struct alignas(64) ExecReport {
    std::uint64_t event_ts;
    std::uint64_t engine_ts;
    std::uint64_t seq_num;
    std::uint64_t order_id;
    std::int64_t exec_price;
    std::int64_t exec_qty;
    std::int64_t leaves_qty;
    std::uint32_t symbol_id;
    std::uint8_t side;
    std::uint8_t status;
    std::uint8_t _pad[2];
};

struct alignas(64) L1Quote {
    std::uint64_t ts;
    std::uint64_t seq_num;
    std::int64_t bid_price;
    std::int64_t bid_qty;
    std::int64_t ask_price;
    std::int64_t ask_qty;
   std::uint32_t symbol_id;
   std::uint8_t _pad[12];
};

struct alignas(64) PriceLevel {
    std::int64_t price;        // offset 0..8    (10^-8 fixed-point)
    std::int64_t total_qty;    // offset 8..16 (10^-8 fixed-point)
    std::uint32_t order_count; // offset 16..20
    std::uint32_t head_order; // offset 20..24
    std::uint32_t tail_order; // offset 24..28
    std::uint32_t slab_idx;    // offset 28..32
    std::uint32_t sorted_pos; // offset 32..36
    std::uint8_t side;         // offset 36..37
    std::uint8_t _pad[27];     // offset 37..64
};

struct alignas(64) VwapScanResult {
    std::int64_t cumulative_qty;     // offset 0..8    (10^-8 fixed-point)
    std::int64_t vwap_price;         // offset 8..16 (10^-8 fixed-point)
    std::uint64_t total_notional_lo; // offset 16..24 (low 64 bits of exact 128-bit sum(p * q))
    std::int64_t total_notional_hi; // offset 24..32 (high 64 bits of exact 128-bit sum(p * q))
    std::uint32_t levels_scanned;    // offset 32..36
    std::uint8_t used_avx512;        // offset 36..37
    std::uint8_t overflowed;         // offset 37..38
    std::uint8_t _pad[26];           // offset 38..64
};

static_assert(sizeof(MarketEvent) == 64 && alignof(MarketEvent) == 64);
static_assert(sizeof(ExecReport) == 64 && alignof(ExecReport) == 64);
static_assert(sizeof(L1Quote) == 64 && alignof(L1Quote) == 64);
static_assert(sizeof(PriceLevel) == 64 && alignof(PriceLevel) == 64);
static_assert(sizeof(VwapScanResult) == 64 && alignof(VwapScanResult) == 64);
static_assert(std::is_trivially_copyable_v<PriceLevel>);
static_assert(std::is_trivially_copyable_v<VwapScanResult>);

static_assert(offsetof(PriceLevel, price) == 0);
static_assert(offsetof(PriceLevel, total_qty) == 8);
static_assert(offsetof(PriceLevel, order_count) == 16);
static_assert(offsetof(PriceLevel, head_order) == 20);
static_assert(offsetof(PriceLevel, tail_order) == 24);
static_assert(offsetof(PriceLevel, slab_idx) == 28);
static_assert(offsetof(PriceLevel, sorted_pos) == 32);
static_assert(offsetof(PriceLevel, side) == 36);

} // namespace lob

extern "C" {

std::int32_t lob_kernel_verify_abi(
    std::size_t event_size,
    std::size_t report_size,
    std::size_t quote_size,
    std::size_t level_size,
    std::size_t vwap_size) noexcept;

std::size_t lob_kernel_batch_notional_sat(
    const lob::MarketEvent* events,
    std::size_t len,
    std::int64_t* out_notionals) noexcept;

/// Sweeps `num_levels` contiguous 64-byte `PriceLevel` structs using AVX-512F/BW to compute
/// cumulative depth (and optional per-level prefix sums into `out_cum_depth`) and exact 128-bit
/// fixed-point VWAP (`sum(price_i * qty_i) / sum(qty_i)` at 10^-8 resolution).
lob::VwapScanResult avx512_scan_levels_and_vwap(
    const lob::PriceLevel* levels,
    std::size_t num_levels,
    std::int64_t* out_cum_depth) noexcept;

lob::VwapScanResult avx2_scan_levels_and_vwap(
    const lob::PriceLevel* levels,
    std::size_t num_levels,
    std::int64_t* out_cum_depth) noexcept;

lob::VwapScanResult neon_scan_levels_and_vwap(
    const lob::PriceLevel* levels,
    std::size_t num_levels,
    std::int64_t* out_cum_depth) noexcept;

} // extern "C"
