# Capability verification matrix

| Claim evaluated | Verification command/evidence | Result |
|---|---|---|
| Workspace formats | `cargo fmt --all -- --check` | Passed. |
| Locked type check/build | `cargo check --workspace --locked`; release build | Passed. |
| Full release tests | `cargo test --workspace --release --locked` | Passed. |
| Strict lint | `cargo clippy --workspace --all-targets --locked -- -D warnings` | Passed. |
| 10M deterministic run | `sim_runner` exact integration test | Passed. |
| All feature compilation | `cargo check --workspace --all-features --locked` | Passed with native unavailable stubs on Windows. |
| Live venue parity | No repository command establishes this | Unverified. |
| Historical data rights | No source evidence | Buyer/legal review required. |

