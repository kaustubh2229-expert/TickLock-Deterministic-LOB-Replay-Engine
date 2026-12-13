# `protocol_codecs`

Provides normalized fixed-layout events and ITCH, OUCH, and FAST encode/decode modules. Decoders consume byte slices and return bounded parse results/errors; callers must provide correct dialect/version assumptions. The runner’s validated path is ITCH 5.0 synthetic replay. Codec round-trip/property tests are in `tests/protocol_roundtrip.rs`; this is not a FIX session implementation or exchange certification.

