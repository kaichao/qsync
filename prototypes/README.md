# qsync prototypes

These binaries are for staged, experiment-driven development. They are not part
of the release build and do not need to keep production-quality APIs.

| Bin | Stage | What it proves |
|---|---|---|
| `m1-tcp` | M1 | Raw multi-connection TCP + file I/O baseline; no SSH/checkpoint/hash |
| `m2-chunk` | M2 | Chunk/帧/调度/校验 built on `qsync-core` |
| `m3-resume` | M3 | meta/bitmap/checkpoint and kill -9 recovery |
| — | M4 | Real `qsync` binary: SSH control plane + end-to-end transfer |
| — | M5 | Experiments against the real `qsync` binary |

M1 is intentionally standalone: it uses only `std` threads and sockets, not
`qsync-core`. M2/M3 reuse core so the production code is exercised.

## M1 commands

```bash
# Local, two child processes, N connections
cargo run --release -p qsync-prototypes --bin m1-tcp -- \
  local --file testdata/test-1G.bin --connections 8 --buffer-size 1MiB --chunk-size 16MiB

# Same thing without host Rust, using the M1 image:
docker build --target m1-runtime -t qsync-m1:dev .
docker run --rm -v "$PWD/testdata:/data:ro" qsync-m1:dev \
  local --file /data/test-1G.bin --connections 8 --buffer-size 1MiB --chunk-size 16MiB

# Two-host: receiver prints READY <port>
cargo run --release -p qsync-prototypes --bin m1-tcp -- \
  receiver --bind 0.0.0.0:41000 --out /data/out.bin --size 1073741824 --connections 8

cargo run --release -p qsync-prototypes --bin m1-tcp -- \
  sender --connect 10.0.0.2:41000 --file testdata/test-1G.bin --connections 8
```

M1 writes frames of `offset u64 + length u32 + payload`; no chunk hash and no
resume. It exists to measure connection-count/buffer/chunk effects, not to be
correct under crashes.

## M2 commands

M2 uses `qsync-core` for the 56-byte frame header, BLAKE3 frame checksums,
chunk hashing, scheduling and offset file I/O.

```bash
cargo run --release -p qsync-prototypes --bin m2-chunk -- \
  local --file testdata/test-1G.bin --connections 8 --chunk-size 16MiB

# Without host Rust:
docker build --target proto-runtime -t qsync-proto:dev .
docker run --rm -v "$PWD/testdata:/data:ro" qsync-proto:dev \
  local --file /data/test-1G.bin --connections 8 --chunk-size 16MiB
```

Receiver verifies every frame checksum, builds a per-chunk BLAKE3 hash from the
frame checksums, writes at absolute offsets, and sends `ACK_COMMIT` after each
chunk. Sender keeps at most two chunks in flight per connection. Local mode
additionally compares the output file hash and all chunk hashes against the
source after the transfer; source full-file and chunk hashes share one read
pass. M2 has no meta file, fsync-before-ACK, or resume; those are M3.

Prototype-only tuning flags:

- `--inflight N` on `sender`/`local`: in-flight chunks per connection. Default
  2, matching the spec; larger values increase the uncommitted rework window.
- `local --no-verify`: skip post-transfer source/output hash checks and tell the
  receiver to skip its output file hash. Use for throughput experiments.
- `receiver --skip-file-hash`: skip only the post-transfer output hash.

## M3 commands

M3 adds `.qsync.part` / `.qsync.meta`, the 88-byte meta format from the spec,
a completion bitmap, per-chunk hashes, and checkpoints. The receiver commits
with `fdatasync(.part)` → atomic meta rewrite → `ACK_COMMIT`; it never ACKs
before both are durable. Resume skips every chunk in the bitmap.

```bash
# Use non-zero data for resume correctness; all-zero chunks have identical hashes.
dd if=/dev/urandom of=testdata/test-1G-random.bin bs=1m count=1024 conv=fsync

cargo run --release -p qsync-prototypes --bin m3-resume -- \
  local --file testdata/test-1G-random.bin --connections 8 --chunk-size 16MiB

# Without host Rust:
docker build --target m3-runtime -t qsync-m3:dev .
docker run --rm --tmpfs /out:rw,size=2g -v "$PWD/testdata:/data:ro" qsync-m3:dev \
  local --file /data/test-1G-random.bin --out /out/out.bin \
  --connections 8 --chunk-size 16MiB --checkpoint-bytes 64MiB
```

`local` prints one JSON object after verification. It starts receiver and
sender as child processes; `--crash-at-percent N` kills both at roughly N%
progress, then runs a resume pass and prints the combined result. Crash mode
caps the checkpoint at `min(checkpoint_bytes, file_size / 32)` so a 1 GiB file
gets multiple checkpoints before the kill.

Standalone receiver/sender flow for manual resume:

```bash
# receiver prints: READY <port> <bitmap-hex-or-dash> <completed> <total>
m3-resume receiver --out /data/out.bin --size 1073741824 \
  --connections 8 --chunk-size 16MiB \
  --source-size 1073741824 --source-mtime-ns 0 --source-ino 0 --source-dev 0

# pass the bitmap printed by the receiver (dash means empty)
m3-resume sender --connect 127.0.0.1:<port> --file /data/test-1G-random.bin \
  --connections 8 --chunk-size 16MiB --resume-bitmap <hex-or-dash>
```

Checkpoint tuning flags (prototype only): `--checkpoint-bytes` and
`--checkpoint-interval-ms` on `receiver` and `local`. `--overwrite` discards
incompatible/residual `.part`/`.meta` state or allows replacing the destination.
M3 still has no SSH/control protocol; M4 moves the bitmap into `config`.
