# `lob_engine`

Currently a small Rust library depending on `core_types`. It is part of the workspace but does not own the end-to-end replay loop. Do not infer a second engine implementation from its name; the operational runner is `sim_runner`, with books in `order_book` and matching in `matching_sim`.

