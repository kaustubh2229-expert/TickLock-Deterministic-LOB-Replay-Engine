# System boundaries and terminology

## Boundaries

```text
Capture file / native RX
        │
        ▼
packet_ingest ── protocol_codecs ── order_book ── matching_sim
        │                                  │             │
        └──────── time/sequence ──────────┘             ▼
                         sim_runner ── strategy ── risk/accounting
                                               │
                                      telemetry / result files
```

The engine owns deterministic replay state. It does not own exchange market-data licenses, NIC firmware, broker sessions, production credentials, research databases, or a service control plane.

## Terms

- **NormalizedEvent:** fixed-layout protocol-independent event consumed by the book.
- **Historical order:** an order reconstructed from market data.
- **Strategy order:** an order emitted by the strategy and submitted to `matching_sim`.
- **Running phase:** the allocator-guarded interval after initialization where heap allocation is forbidden when enabled.
- **Wire timestamp:** capture/NIC timestamp associated with packet arrival.
- **Exchange timestamp:** timestamp encoded by the feed or exchange message.
- **Digest:** SHA-256 state stream used to compare replay results, not a cryptographic proof of market-data authenticity.

