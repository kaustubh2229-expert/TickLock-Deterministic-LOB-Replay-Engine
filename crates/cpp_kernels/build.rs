use std::env;

fn main() {
    println!("cargo:rerun-if-changed=cpp/include/lob_abi.hpp");
    println!("cargo:rerun-if-changed=cpp/src/kernels.cpp");
    println!("cargo:rerun-if-changed=cpp/src/avx512_kernels.cpp");

    // Baseline C++20 kernels (portable across all CPUs; no AVX-512 codegen).
    cc::Build::new()
        .cpp(true)
        .std("c++20")
        .include("cpp/include")
        .file("cpp/src/kernels.cpp")
        .warnings(true)
        .compile("lob_cpp_kernels");

    // Dedicated AVX-512F + AVX-512BW translation unit guarded by runtime CPUID dispatch.
    let target_arch =
env::var("CARGO_CFG_TARGET_ARCH").unwrap_or_default();
    let target_env =
env::var("CARGO_CFG_TARGET_ENV").unwrap_or_default();

    let mut avx_build = cc::Build::new();
    avx_build
        .cpp(true)
        .std("c++20")
        .include("cpp/include")
        .file(if target_env == "msvc" {
            "cpp/src/avx512_stub.cpp"
        } else {
            "cpp/src/avx512_kernels.cpp"
        })
        .warnings(true);

    if target_arch == "x86_64" {
        if target_env == "msvc" {
             avx_build.flag("/arch:AVX512");
        } else {
             avx_build.flag("-mavx512f").flag("-mavx512bw");
        }
    }

    avx_build.compile("lob_cpp_avx512");
}
