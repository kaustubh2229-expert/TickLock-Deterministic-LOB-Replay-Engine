# LOB simulator PDF reconstruction
## 📜 License
**BSL-1.1** — Free for learning & research. Commercial use requires a license. See [LICENSE](./LICENSE) file.
Source: project 7.pdf (509 pages). Latest named file revisions selected; workspace membership merged. Original extracted text included for auditing earlier revisions and snippets. PDF line wrapping and prose boundaries may require manual repair. Rust toolchain unavailable here; no compilation or tests performed. C/C++ components retained as specified in source. Hardware features require appropriate Linux drivers and SDKs. Review deployment script before running as root.

```sh
cargo test --workspace --release
cargo run -p sim_runner --release -- --verify-determinism --events 1000000
cargo run -p sim_runner --release -- --strategy obim --events 1000000
cargo run -p sim_runner --release -- --strategy obim --verify-determinism --events 1000000
```

OBIM parameters are configurable with `--obim-*` flags; see `TEST.md` and
`reports/obim/OBIM_IMPLEMENTATION.md` for the supported options and validation
results. Historical PCAPs can be replayed with `--pcap <path>`.

## TickLock Research Terminal

Start the single-port local dashboard with:

```powershell
cargo run -p ticklock_server
```

Open http://127.0.0.1:4777. Strategies, generated/uploaded datasets, run
configurations, and measured reports persist in SQLite under `ticklock-data/`.
OBIM and the existing market-maker are registered as built-ins; custom
declarative rules execute through the same `sim_runner::run_pcap_replay` engine.
See [DASHBOARD.md](DASHBOARD.md) for API, release, and troubleshooting details.
