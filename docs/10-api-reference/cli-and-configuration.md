# CLI and configuration reference

```text
ticklock [diff --run-a FILE --run-b FILE]
         [--pcap FILE] [--events N] [--seed N]
         [--strategy market_maker|mm|obim]
         [--verify-determinism] [--bench] [--pin-core N]
         [--feed-latency-ns N] [--order-latency-ns N]
         [OBIM options]
```

OBIM options are `--obim-depth`, `--obim-entry-bps`, `--obim-exit-bps`, `--obim-max-position`, `--obim-order-qty`, `--obim-max-spread-ticks`, `--obim-stop-loss-ticks`, `--obim-take-profit-ticks`, `--obim-cooldown-ns`, and `--obim-exit-policy passive|ioc`.

Defaults are defined in `ReplayConfig`, `ObimConfig`, and `MarketMakerConfig`, not in this document. CLI numeric parse failures panic; missing PCAPs return a replay error that the current `main` reports through `expect`.

