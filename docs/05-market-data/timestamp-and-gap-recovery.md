# Timestamp normalization, sequence gaps, and multi-stream behavior

`packet_ingest::time_sync` aligns wire/NIC-style timestamps to exchange timestamps using monotonic integer nanosecond arithmetic. Its merge queue uses deterministic ordering fields such as venue and sequence values. Recovery state records expected sequence, gap detection, retransmission-request modeling, out-of-order observations, and stale-book invalidation.

These are deterministic replay mechanisms, not a live recovery service. The engine can model a request and invalidation outcome; it does not contact an exchange or guarantee that a missing multicast packet can be reconstructed. A multi-venue replay must supply venue identifiers, sequence semantics, timestamp assumptions, and tie-break policy appropriate to the source capture.

