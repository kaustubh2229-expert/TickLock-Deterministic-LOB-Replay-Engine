# Ingestion and protocol support

`packet_ingest` reads PCAP/PCAPNG metadata and payloads through mmap-oriented capture types, parses Ethernet/IPv4/UDP framing, normalizes timestamp resolution/offset metadata, and exposes packet descriptors. `kernel_bypass` can feed the same source abstraction from offline capture or optional native RX paths.

`protocol_codecs` contains ITCH, OUCH, and FAST modules plus normalized event types. The runner currently decodes the synthetic/validated ITCH feed path. OUCH and FAST structures are reusable codec surfaces; their presence is not a claim of complete session behavior or venue certification. There is no FIX session engine in this workspace.

Feed data is untrusted input. Bounds checks, malformed-message errors, sequence state, stale-book invalidation, and deterministic gap/retransmission modeling must be retained when adding a venue dialect. PCAP/PCAPNG timestamps and exchange timestamps are distinct fields; see [`timestamp-and-gap-recovery.md`](timestamp-and-gap-recovery.md).

