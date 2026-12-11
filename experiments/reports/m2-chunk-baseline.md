# Experiment: M2 chunk/frame/checksum baseline and tuning

- **Date (UTC)**: 2026-12-10
- **Configs**:
  - `experiments/configs/m2-compare-tmpfs.json`
  - `experiments/configs/m2-tune-tmpfs.json`
  - `experiments/configs/m2-compare.json`
  - `experiments/configs/m2-tune.json`
- **Raw results**:
  - `experiments/results/m2-compare-tmpfs-20261210T232150Z/`
  - `experiments/results/m2-compare-tmpfs-20261210T232626Z/`
  - `experiments/results/m2-tune-tmpfs-20261210T232514Z/`
  - `experiments/results/m2-compare-20261210T231645Z/`
  - `experiments/results/m2-tune-20261210T231127Z/`
- **Runner**: Docker, image `qsync-proto:dev` (built from `rust:1.100.1`,
  runtime `debian:13-slim`)
- **Host**: macOS 14.2.1, x86_64, 12 host CPUs; Docker Desktop VM exposes 8
  CPUs and 16 GiB RAM
- **Host load**: variable during the session (roughly 4–20 load average on the
  12-CPU host). The tmpfs diagnostic runs were taken while load was about 4–6.
- **Source**: `testdata/test-1G.bin` (1 GiB zeros)
- **Fixed parameters**: 1 MiB frame payload, 16 MiB chunk, 1 MiB M1 buffer,
  5 repeats per point, one discarded warm-up pass

## Correction to the previous report

An earlier version of this report used one disk-backed comparison and concluded
that M2 was 17% slower than M1 at 8 connections. Follow-up runs with a warm-up
pass and a tmpfs-backed source/output show that result was not stable: host
load and 1 GiB output writeback dominated the disk-backed run. This report
supersedes the earlier conclusion.

## Hypothesis

M2 adds a 56-byte header, one full BLAKE3 pass on each side (send checksum and
receive verification), a per-chunk hash from frame checksums, and one
`ACK_COMMIT` per chunk. On a memory-backed path the extra CPU should cost only a
few percent at 8 connections, because eight workers overlap hashing with
network and file I/O. A larger in-flight chunk window might reduce ACK stalls,
but it also increases the uncommitted rework window.

## Variables

- Storage path: tmpfs (source and output in RAM) vs disk-backed container
  `/tmp`.
- Implementation: `m1-tcp` raw TCP vs `m2-chunk` framed/checksummed.
- In-flight window: 2, 4, 8 chunks per connection (M2 only).
- Local verification: enabled vs `--no-verify`.

## Commands

```bash
docker build --target proto-runtime -t qsync-proto:dev .

# Protocol/hash overhead on a memory-backed path, 8 connections.
python3 -I experiments/scripts/run_m2_compare.py \
  experiments/configs/m2-compare-tmpfs.json --skip-build

# In-flight window on the same path.
python3 -I experiments/scripts/run_m2_tune.py \
  experiments/configs/m2-tune-tmpfs.json --skip-build

# Disk-backed end-to-end comparison (noisier; includes output writeback).
python3 -I experiments/scripts/run_m2_compare.py \
  experiments/configs/m2-compare.json --skip-build
```

Both runners perform one full warm-up pass before recording.

## Results

### Tmpfs, 8 connections, 5 repeats per run

Two independent tmpfs runs, 10 M2 samples total:

| implementation | median MiB/s | min / max | M2/M1 |
|---|---:|---:|---:|
| M1 `m1-tcp` | 1991.5 | 1638.3 / 2039.9 | — |
| M2 `m2-chunk` | 1885.3 | 1659.1 / 1961.5 | 0.95 |

Per-run medians varied with host load: M1 2029.7 → 1921.7 MiB/s and M2
1941.7 → 1724.8 MiB/s (ratios 0.96 and 0.90). All 10 M2 runs reported
`file_hash_ok=true`, `chunk_hashes_ok=true`, and `output_size_ok=true`.

### In-flight window, tmpfs, 8 connections, 5 repeats

| in-flight chunks | median sender MiB/s | min / max |
|---:|---:|---:|
| 2 | 1899.1 | 1692.6 / 1927.1 |
| 4 | 1854.3 | 1760.2 / 1993.2 |
| 8 | 1926.1 | 1731.1 / 2000.8 |

No consistent gain from a larger window; the spread is larger than the
difference between medians.

### Disk-backed, 8 connections, 5 repeats

| implementation | median MiB/s | min / max | M2/M1 |
|---|---:|---:|---:|
| M1 `m1-tcp` | 1846.7 | 1206.5 / 1958.0 | — |
| M2 `m2-chunk` | 1408.5 | 825.1 / 1564.2 | 0.76 |

This run is retained for the record but is not used to infer protocol cost: the
M2 range spans 825–1564 MiB/s and the M1 range spans 1206–1958 MiB/s. The
container writes a fresh 1 GiB output on each run, so page-cache writeback and
host CPU contention dominate.

### Local verification cost

On the disk-backed tuning run at 8 connections and in-flight 2, the median
`local` process wall time was 5.50 s with full verification and 1.91 s with
`--no-verify`. The transfer throughput fields are the same in both modes; only
the post-transfer source/output hash checks differ. The tmpfs tuning run with
verification took about 3.3–3.4 s per local run.

## Observations

- M2's framing, BLAKE3 verification, chunk hashing, and per-chunk ACK cost about
  5% at 8 connections on a warmed memory-backed path. This is the useful
  protocol-overhead estimate.
- The earlier 17% figure was not reproducible after warm-up and tmpfs
  isolation. Disk-backed measurements move by more than the protocol overhead
  because of writeback and host load.
- Increasing in-flight from 2 to 4 or 8 did not improve tmpfs throughput. The
  earlier disk-backed appearance of a gain was within run-to-run noise. Keeping
  2 avoids doubling the uncommitted rework window.
- The receiver reports almost the same throughput as the sender in all runs, so
  the receive path is not the single bottleneck.
- Full local verification is expensive: it hashes the source (full file and
  chunk hashes) and the output. `--no-verify` is appropriate for throughput
  experiments; default verification remains for correctness checks. Source
  full-file and chunk hashes now share one read pass.

## Decision

- Keep v0.1 defaults: 1 MiB frames, 16 MiB chunks, 8 connections, in-flight 2.
- Do not change the spec or default behavior based on the earlier 17% result.
- Keep `--inflight N`, `--no-verify` (local), and `--skip-file-hash` (receiver)
  as prototype-only tuning knobs; they are not production defaults.
- Use warm-up and tmpfs for protocol-level experiments; use disk-backed runs
  only for end-to-end sanity.
- Treat ~5% as the M2 integrity overhead at 8 connections. Any further reduction
  belongs in M5 CPU profiling, not in a spec change.

## Follow-up

1. M3: meta/bitmap/checkpoint, fsync-before-ACK, kill -9 resume.
2. Re-run on a 10 GiB source and bare-metal 10/25/40GbE hardware; the 1 GiB
   source fits in memory and does not exercise disk or NIC limits.
3. In M5, profile sender/receiver CPU and evaluate whether ACK batching or
   BLAKE3 parallelism changes the 8-connection knee.

## Raw-data integrity

- `meta.json` present: yes for all listed runs
- `raw.jsonl` present: yes for all listed runs
- `runs.csv` present: yes for all listed runs
- All runs `output_size_ok=true`: yes
- All M2 verification runs `file_hash_ok=true` and `chunk_hashes_ok=true`: yes
- All tmpfs/in-flight tuning runs `file_hash_ok=true` and
  `chunk_hashes_ok=true`: yes
