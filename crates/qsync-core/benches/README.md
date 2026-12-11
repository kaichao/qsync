# Micro-benchmarks

Add Criterion benches here once the corresponding core types exist:

- `frame_codec.rs` — 56-byte header encode/decode + BLAKE3 payload verification
- `bitmap.rs` — set/get/count/bytes round-trip
- `scheduler.rs` — atomic next-chunk dispatch

End-to-end throughput experiments are not Criterion benches; they live in
`experiments/` because they need two processes/hosts and large files.
