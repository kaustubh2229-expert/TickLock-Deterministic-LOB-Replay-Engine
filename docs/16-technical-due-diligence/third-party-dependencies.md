# Third-party dependency review

Direct dependencies and their purposes are listed in [`THIRD_PARTY_NOTICES.md`](../../THIRD_PARTY_NOTICES.md). `Cargo.lock` records the resolved graph for this workspace, but library consumers resolve dependencies from manifests. A handover should run a fresh advisory and license scan against the exact commit and archive the results.

The repository does not bundle DPDK, ef_vi, Python, a C++ compiler, exchange SDKs, proprietary feeds, or driver firmware. Those are external acquisition/deployment dependencies.

