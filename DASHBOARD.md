# TickLock Research Terminal

This workspace now includes `ticklock_server`, a single-process local research terminal. The server uses Axum for typed HTTP/SSE routes, SQLx/SQLite WAL for persistent strategies, datasets and runs, and calls `sim_runner::run_pcap_replay` directly on bounded blocking workers. The small Dioxus 0.7 UI crate contains the reusable Rust UI entry point; the production server serves the same-origin terminal shell and browser application assets from the Rust process.

## Run locally

Prerequisites: Rust stable and a C/C++ compiler required by the existing `cpp_kernels` crate.

PowerShell:

```powershell
cargo run -p ticklock_server
Start-Process http://127.0.0.1:4777
```

Linux/macOS:

```bash
cargo run -p ticklock_server
xdg-open http://127.0.0.1:4777 # or open on macOS
```

The default bind is loopback `127.0.0.1:4777`. Set `TICKLOCK_BIND` to an explicit address when deploying behind authentication. Set `TICKLOCK_DATA_DIR` to select the application data directory; it contains the SQLite database and PCAP files. The release artifact is `target/release/ticklock_server(.exe)` and serves the HTML/CSS/JS assets from the binary constants, so no frontend runtime or second port is needed.

## Workflow

Use **Strategy Library** for the built-in OBIM and market-maker registrations. **Strategy Builder** accepts the same JSON representation used by the API, validates it, and stores a new immutable version. **Backtesting** generates or selects a dataset and starts a run. The worker executes the real engine and stores measured counters, fixed-point ledger values, throughput, and four SHA-256 digests. **Run History** reads those persisted results.

The supported declarative conditions currently include `always`, `position_positive`, `position_negative`, `imbalance_above`, and `spread_at_most`; actions include `long`, `short`, `flatten`, and `none`. Unsupported rules fail validation. The compiled representation is bounded and uses the existing `ExecutionStrategy` callbacks; no user Rust or shell code is executed.

Example API flow:

```powershell
$d = Invoke-RestMethod http://127.0.0.1:4777/api/v1/datasets/generate -Method Post -ContentType application/json -Body '{"events":100000}'
$s = Invoke-RestMethod http://127.0.0.1:4777/api/v1/strategies
$body = @{ strategy_id=$s[0].id; dataset_id=$d.id; seed=16045690984503098046; verify_determinism=$true } | ConvertTo-Json
Invoke-RestMethod http://127.0.0.1:4777/api/v1/runs -Method Post -ContentType application/json -Body $body
Invoke-RestMethod http://127.0.0.1:4777/api/v1/runs
```

## Limitations

PCAP upload event counts are recorded as unknown until replay. Run cancellation is cooperative at the job boundary; an already-running engine call is allowed to finish so deterministic state is not interrupted. Replay Explorer event samples and advanced equity curves are not yet persisted. Kernel-bypass hardware setup remains Linux-specific and is outside the loopback dashboard path. Browser/API timing is not engine nanosecond latency.

The default loopback bind and upload limit are intentional. Do not expose this server directly to a network without authentication and an upload/storage policy.
