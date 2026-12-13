# Security policy

## Scope

TickLock parses packet captures, calls optional native code, can load dynamic strategy libraries, and can expose optional PyO3 bindings. Those are security-sensitive boundaries. The engine is a simulator; it is not a network-facing service and the dashboard/server components have been removed.

## Reporting

Do not disclose a suspected vulnerability in a public issue before coordinating with the repository owner. The current license identifies GitHub Issues as the contact route; an acquiring organization should replace that route with a controlled security contact before operational deployment.

## Current controls and limitations

- Packet parsing has explicit bounds checks and returns decode errors rather than assuming a valid capture.
- `core_types` forbids unsafe code; allocator, mmap, order-book, and native paths necessarily contain reviewed unsafe boundaries.
- Dynamic plugins are trusted code loaded from a caller-selected path. They are not sandboxed.
- DPDK, ef_vi, and C/C++ kernels run outside Rust’s memory-safety model.
- No penetration test, formal verification, security certification, or production incident history is included in this checkout.

See [`docs/13-security/security-and-risk.md`](docs/13-security/security-and-risk.md) for the threat model and remaining risk register.

