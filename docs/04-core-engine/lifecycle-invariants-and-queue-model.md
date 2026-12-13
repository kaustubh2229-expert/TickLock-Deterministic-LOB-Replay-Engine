# Order lifecycle, queue position, and invariants

Historical orders enter the book from normalized feed events. New, cancel, modify, and trade events update fixed-capacity nodes and level aggregates. Strategy orders are tracked separately by `MatchingSimulator`, with submitted, resting, partial, filled, canceled, and rejected states.

Queue estimates track quantity ahead/behind and account for proportional cancellation when an exact historical anchor is unavailable. A reconstructed queue is a model of the observed feed; hidden orders, dropped messages, and venue-specific priority changes remain uncertainty sources.

Core invariants include non-crossed visible books, level totals matching linked orders, order-map/slab consistency, stable FIFO links, no duplicate identifiers, and deterministic fill order. `verify_invariants` is a diagnostic assertion path and should be enabled in validation, not treated as a substitute for production monitoring.

