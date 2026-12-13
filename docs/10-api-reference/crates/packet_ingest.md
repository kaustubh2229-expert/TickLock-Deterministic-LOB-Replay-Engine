# `packet_ingest`

Provides mmap capture access, PCAP/PCAPNG record parsing, packet descriptors, wire framing, timestamp normalization, deterministic multi-stream merge, and sequence-gap recovery state. Inputs are untrusted bytes. `ingest_harness.rs` validates endian/timestamp variants, TSO offsets, mmap/zero-copy behavior, and gap reporting.

