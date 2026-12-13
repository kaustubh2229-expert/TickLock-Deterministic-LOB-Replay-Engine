# Platforms, installation, and troubleshooting

## Windows

The deterministic offline workspace, synthetic replay, PCAP parsing, tests, and unavailable-device native stubs were validated on Windows in this checkout. Install Rust stable and a compatible MSVC C/C++ toolchain. DPDK and ef_vi real-device paths are not expected to run on Windows.

## Linux

Linux is the intended platform for `mmap`, CPU affinity, huge pages, DPDK, and ef_vi integration. Install a C compiler and the vendor SDKs before enabling `kernel_bypass` features. Privileged setup and NIC binding are outside this repository and must be reviewed independently.

## macOS

The portable Rust simulation path is the relevant target. Linux-only native dependencies and affinity/huge-page behavior are not supported by the repository’s validation evidence.

## Common failures

- `mmap open failed`: the supplied PCAP path does not exist or is inaccessible.
- DPDK/ef_vi unavailable-device warning: headers were not found; the build selected deterministic stubs.
- ABI verification failure: the Rust/C++ layouts or native build do not match; stop and inspect the build toolchain.
- allocation violation: a running-phase path allocated; investigate before interpreting performance.

