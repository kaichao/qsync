# Experiment: M1 TCP baseline

- **Date (UTC)**: 2026-12-10
- **Configs**:
  - `experiments/configs/m1-connections.json`
  - `experiments/configs/m1-buffer-size.json`
- **Raw results**:
  - `experiments/results/m1-connections-20261210T134237Z/`
  - `experiments/results/m1-buffer-size-20261210T134315Z/`
- **Runner**: Docker, image `qsync-m1:dev` (built from `rust:1.100.1`, runtime `debian:13-slim`)
- **Host**: macOS 14.2.1, x86_64, 12 CPUs; Docker Desktop
- **Source**: `testdata/test-1G.bin` (1 GiB zeros), bind-mounted read-only into the container
- **Payload**: 1 MiB frames; 16 MiB chunks; 3 repeats per point

## Hypothesis

1. Throughput should increase with parallel TCP connections until the
   container/loopback CPU or file path saturates.
2. A 1 MiB buffer should be enough for the loopback baseline; larger buffers may
   help slightly but should not change the knee materially.

## Results

### Connection sweep (1 MiB buffer)

| connections | median sender MiB/s | min | max |
|---:|---:|---:|---:|
| 1 | 656.2 | 595.3 | 691.6 |
| 2 | 1150.4 | 1146.1 | 1181.9 |
| 4 | 1593.8 | 1533.4 | 1608.7 |
| 8 | 1811.6 | 1642.2 | 1870.0 |
| 16 | 1804.0 | 1759.8 | 1827.5 |
| 32 | 1717.4 | 1664.0 | 1749.2 |

### Buffer sweep (8 connections)

| buffer | median sender MiB/s | min | max |
|---|---:|---:|---:|
| 256 KiB | 1680.6 | 1508.2 | 1695.2 |
| 512 KiB | 1751.3 | 1532.6 | 1788.2 |
| 1 MiB | 1843.7 | 1721.1 | 1889.3 |
| 2 MiB | 1899.6 | 1863.7 | 1904.9 |
| 4 MiB | 1935.2 | 1872.8 | 1982.3 |

All 33 runs reported `output_size_ok=true` (output file size equals source size).
M1 does not hash content, so this is a size check only.

## Observations

- Single connection is about 0.64 GiB/s; 2 connections reach 1.12 GiB/s, 4 reach
  1.56 GiB/s, and 8 reach 1.77 GiB/s. The knee is at 8 connections on this host.
- 16 and 32 connections do not improve throughput; they add connection setup and
  scheduler overhead. This supports the v0.1 default of 8.
- 2 MiB and 4 MiB buffers are ~3–5% faster than 1 MiB, but 1 MiB remains
  competitive and keeps the per-worker memory floor low. No evidence here is
  strong enough to change the spec default.
- These numbers are **Docker Desktop loopback + bind-mount** measurements. They
  test the Rust TCP/file/thread path, not a real 10/25/40GbE NIC. Treat them as a
  functional and relative baseline, not a hardware throughput claim.

## Decision

- Keep M1 defaults: 8 connections, 1 MiB buffer, 16 MiB chunk.
- Do not add automatic parallel/buffer tuning in v0.1. Revisit 2–4 MiB buffers
  and connection count in M5 on bare-metal 10GbE+ hardware.
- M2 should reuse this dynamic-chunk/connection shape, switch to the 56-byte
  frame plus BLAKE3/chunk hashing, and check that checksum overhead does not move
  the 8-connection knee dramatically.

## Follow-up

1. Re-run the same configs on bare metal with a real NIC and NVMe/HDD targets.
2. Add a `m2-chunk` comparison against M1 to measure checksum/framing overhead.
   Done in [m2-chunk-baseline.md](m2-chunk-baseline.md).
3. Test 10 GiB source files to expose page-cache effects (1 GiB fits comfortably
   in host memory; the 10 GiB case is the real target).
