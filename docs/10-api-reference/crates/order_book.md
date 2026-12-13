# `order_book`

`LimitOrderBook` and `OrderBookConfig` implement fixed-capacity bid/ask levels, intrusive order links, `OrderMap`, cancel/replace, execution, snapshots, and invariant checking. The crate depends on `core_types`, `mem_infra`, and `cpp_kernels` for optional accelerated scans. `lob_invariants.rs` covers FIFO behavior, large active books, randomized invariants, zero allocation, and SIMD/scalar parity.

