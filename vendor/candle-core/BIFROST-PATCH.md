# Temporary Candle ZIP dependency patch

Production sources and license are from the crates.io `candle-core` 0.9.2 package (upstream Candle commit `3b39794c14b1de8ba4c2d10d49354d557a415547`, archive SHA-256 `c15b675b80d994b2eadb20a4bbe434eabeb454eac3ee5e2b4cf6f147ee9be091`). The only source adaptations are in `npy.rs` and `pickle.rs`: ZIP 9 returns fallible entry names, and these loaders now propagate those errors.

Until `qwen3-asr` can use a Candle release with a patched ZIP dependency, this path-based Cargo patch keeps the ASR dependency graph on the existing Candle API while requiring ZIP 9.0.5 or later within major 9. The upstream tests, examples, benches, and development dependencies are omitted from the vendored copy. Remove this patch when the upstream chain includes a compatible fix.
