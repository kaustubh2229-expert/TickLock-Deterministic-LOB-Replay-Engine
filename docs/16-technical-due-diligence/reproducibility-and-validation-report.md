# Reproducibility and validation report

Recorded toolchain: `rustc 1.100.1 (20ddd0171 2026-11-25)`, host `x86_64-pc-windows-msvc`. The restricted environment denied CPU/OS WMI queries, so hardware identity is unknown and benchmark results are non-portable.

Passed commands included formatting, locked check/build/test, strict clippy, all-features check, targeted order-book/ingest/strategy tests, the exact corrected 10M test, and CLI default/OBIM/verification/bench runs. Rustdoc and doc-tests remain a final validation command for this documentation change and must be run before handover.

