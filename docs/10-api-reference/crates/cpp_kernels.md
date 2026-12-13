# `cpp_kernels`

Builds native C++ kernels and exposes Rust bindings for ABI verification, level scans, VWAP, and SIMD dispatch/scalar fallback. The build uses `cc`; compiler and target ISA determine the generated native code. Rust/C++ layout assertions and scalar-vs-dispatch tests are the primary evidence.

