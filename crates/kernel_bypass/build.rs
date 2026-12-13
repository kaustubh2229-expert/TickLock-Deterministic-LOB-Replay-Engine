use std::env;
use std::process::Command;

fn main() {
    println!("cargo:rerun-if-changed=csrc/dpdk_shim.c");
    println!("cargo:rerun-if-changed=csrc/dpdk_stub.c");
    println!("cargo:rerun-if-changed=csrc/efvi_shim.c");
    println!("cargo:rerun-if-changed=csrc/efvi_stub.c");
    println!("cargo:rerun-if-env-changed=DPDK_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=DPDK_LIB_DIR");
    println!("cargo:rerun-if-env-changed=EFVI_INCLUDE_DIR");
    println!("cargo:rerun-if-env-changed=EFVI_LIB_DIR");

    if env::var_os("CARGO_FEATURE_DPDK").is_some() {
        build_dpdk_shim();
    }
    if env::var_os("CARGO_FEATURE_EF_VI").is_some() {
        build_efvi_shim();
    }
}

fn build_dpdk_shim() {
    let mut build = cc::Build::new();
    build.file("csrc/dpdk_shim.c").std("c11").warnings(true);

    let mut configured = false;

    if let Ok(inc) = env::var("DPDK_INCLUDE_DIR") {
        build.include(&inc);
        configured = true;
    }
    if let Ok(lib) = env::var("DPDK_LIB_DIR") {
        println!("cargo:rustc-link-search=native={lib}");
        for name in [
            "rte_eal",
            "rte_ethdev",
            "rte_mbuf",
            "rte_mempool",
            "rte_ring",
        ] {
            println!("cargo:rustc-link-lib={name}");
        }
    }

    if !configured {
        if let Ok(cflags) = Command::new("pkg-config")
            .args(["--cflags", "libdpdk"])
            .output()
        {
            if cflags.status.success() {
                let text = String::from_utf8_lossy(&cflags.stdout);
                for tok in text.split_whitespace() {
                    if let Some(dir) = tok.strip_prefix("-I") {
                        build.include(dir);
                    } else {
                        build.flag(tok);
                    }
                }
                configured = true;
            }
        }

        if let Ok(libs) = Command::new("pkg-config")
            .args(["--libs", "libdpdk"])
            .output()
        {
            if libs.status.success() {
                let text = String::from_utf8_lossy(&libs.stdout);
                for tok in text.split_whitespace() {
                    if let Some(dir) = tok.strip_prefix("-L") {
                        println!("cargo:rustc-link-search=native={dir}");
                    } else if let Some(lib) = tok.strip_prefix("-l") {
                        println!("cargo:rustc-link-lib={lib}");
                    }
                }
            }
        }
    }

    if !configured {
        println!("cargo:warning=DPDK headers not found; compiling unavailable-device stubs");
        cc::Build::new()
            .file("csrc/dpdk_stub.c")
            .std("c11")
            .warnings(true)
            .compile("kb_dpdk_shim");
        return;
    }

    build.compile("kb_dpdk_shim");
}

fn build_efvi_shim() {
    if env::var_os("EFVI_INCLUDE_DIR").is_none() {
        println!("cargo:warning=ef_vi headers not found; compiling unavailable-device stubs");
        cc::Build::new()
            .file("csrc/efvi_stub.c")
            .std("c11")
            .warnings(true)
            .compile("kb_efvi_shim");
        return;
    }

    let mut build = cc::Build::new();
    build.file("csrc/efvi_shim.c").std("c11").warnings(true);

    if let Ok(inc) = env::var("EFVI_INCLUDE_DIR") {
        build.include(inc);
    } else {
        build.include("/usr/include");
    }

    if let Ok(lib) = env::var("EFVI_LIB_DIR") {
        println!("cargo:rustc-link-search=native={lib}");
    }
    println!("cargo:rustc-link-lib=ciul1");

    build.compile("kb_efvi_shim");
}
