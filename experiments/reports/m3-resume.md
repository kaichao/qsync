# Experiment: M3 checkpoint / kill -9 resume

- **Date (UTC)**: 2026-12-11
- **Config**: `experiments/configs/m3-resume.json`
- **Raw results**: `experiments/results/m3-resume-20261211T002631Z/`
- **Runner**: Docker, image `qsync-m3:dev` (built from `rust:1.100.1`)
- **Host**: macOS 14.2.1, x86_64, Docker Desktop 29.9.3; container has 8
  CPUs and 16 GiB RAM
- **Source**: `testdata/test-1G-random.bin` (1 GiB from `/dev/urandom`,
  SHA-256 `733a6fedc69184c256d8e75dd84c6e6d4625726e5e147cb0594776e4bc3eb5e4`).
  Non-zero data matters here: with an all-zero file all 64 chunk hashes are
  identical, so the chunk-hash check cannot detect chunk ordering or placement
  errors. This file yields 64 distinct chunk hashes.
- **Warm-up**: one discarded run per crash point
- **Measured runs**: 3 repeats per crash point, 9 total

## Hypothesis

If the receiver commits only after `fdatasync(.part)` and an atomic meta update,
then a `kill -9` at any progress point should leave either the previous or the
new checkpoint. A rerun should skip every committed chunk, retransmit the rest,
and finish with the same BLAKE3 as the source. The retransmitted amount should
equal `file_size - committed_bytes`; no committed chunk should be sent again.

## Review corrections

- Earlier M3 runs used `testdata/test-1G.bin`, which is all zeros. Every chunk
  hash was identical, so the per-chunk comparison could not detect wrong chunk
  placement. This report uses a non-zero random file and was rerun from scratch.
- `local` now verifies the final file and chunk hashes before printing its JSON,
  so a hash mismatch cannot produce a success-looking result line.
- `local` now rejects `--out` pointing at the source file, even with
  `--overwrite`.
- `TransferMeta::validate` now rejects a non-zero hash for an uncommitted chunk,
  matching the spec's zero-fill rule.

## Variables

- Crash point: target 10%, 50%, 90% of the file. The first pass kills both the
  receiver and sender with `SIGKILL`, then a second pass resumes.
- Fixed: 8 connections, 16 MiB chunks, 2 in-flight chunks per connection,
  1 MiB frames.
- Checkpoint policy: 64 MiB requested; crash mode caps it at
  `min(64 MiB, file_size / 32) = 32 MiB` so a 1 GiB transfer has multiple
  checkpoints before the crash. The resume pass uses the same value.
- Storage: tmpfs for source and output; this isolates checkpoint correctness
  from disk writeback. End-to-end disk throughput is not measured here.

## Commands

```bash
# Non-zero source; the SHA-256 is recorded in meta.json.
dd if=/dev/urandom of=testdata/test-1G-random.bin bs=1m count=1024 conv=fsync

docker build --target m3-runtime -t qsync-m3:dev .

python3 -I experiments/scripts/run_m3_resume.py \
  experiments/configs/m3-resume.json --skip-build
```

The runner runs `m3-resume local --crash-at-percent N` in a fresh tmpfs
container. `local` starts the receiver and sender as child processes, polls the
atomic `.qsync.meta` for committed progress, kills both at the target, then
starts a second receiver/sender pair and lets it resume.

## Results

Medians of 3 successful runs per crash point:

| crash target | committed chunks | committed bytes | resent bytes | resumed chunks | checkpoints (resume) | wall ms | sender MiB/s | receiver MiB/s | resent / remaining |
|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 10% | 8 | 128 MiB | 896 MiB | 8 | 28 | 2728.3 | 1665.5 | 1671.9 | 1.000 |
| 50% | 32 | 512 MiB | 512 MiB | 32 | 16 | 2790.4 | 1676.4 | 1690.2 | 1.000 |
| 90% | 59 | 944 MiB | 80 MiB | 59 | 3 | 2813.5 | 1449.1 | 1502.0 | 1.000 |

`wall_ms` covers the killed first pass, the resume pass and the local source
hash verification; sender and receiver throughput are from the resume pass
only. All 9 measured runs exited 0 and
reported `output_size_ok=true`. The receiver reported the same full-file BLAKE3
in every run:
`899efc6a7185369382b727c63e9ed539907a5fbb08bde13079d118109e541ec0`.
The local verifier compares that hash and all per-chunk hashes with the source;
a mismatch makes the process exit non-zero, so all measured runs passed both
checks. All 64 per-chunk hashes are distinct for this source.

The 10% target commits at the next checkpoint boundary, so the observed
committed progress is 8 chunks (12.5%). The 50% target lands exactly on
32 chunks (50%); the 90% target commits at the next 32 MiB boundary, a median
of 59 chunks (92.2%).

## Observations

- Resume skips exactly the committed prefix: `resumed_chunks` equals the
  checkpoint's `committed_chunks` in every run, and `resent_bytes` equals
  `file_size - committed_bytes`.
- `duplicate_bytes` on the resume receiver is 0 because the sender's resume
  bitmap excludes every committed chunk. The data that was received but not
  committed before `kill -9` is still retransmitted; the experiment measures
  that as part of `resent_bytes`, not as committed-chunk duplication.
- With the 32 MiB crash checkpoint, the theoretical rework bound is
  `32 MiB + 8 connections × 2 in-flight × 16 MiB = 288 MiB`. The observed
  resent amount never exceeds the remaining uncommitted bytes. With the v0.1
  default checkpoint of 256 MiB, the corresponding bound is
  `256 MiB + 256 MiB = 512 MiB` (spec section 11.3).
- Checkpoint frequency dominates the receiver's checkpoint count: the 10%
  crash leaves 56 chunks to transfer and produces a median of 28 checkpoints;
  the 90% crash leaves 5 chunks and produces 3.
- Throughput on this tmpfs run is about 1.45–1.69 GiB/s in both directions.
  It is slightly lower than the M2 no-checkpoint result (about 1.88 GiB/s)
  because every 32 MiB checkpoint pays `fdatasync`, meta rewrite, rename and
  directory fsync. The 90% resume moves only 80 MiB, so process startup and
  finalization weigh more there. This is a checkpoint-cost observation, not a
  tuned comparison; the default 256 MiB checkpoint will pay it less often.
- The coordinator also commits when every worker is waiting for a commit
  (`finished + waiting == connections`), so a slow 2 s timer cannot leave all
  workers blocked with only 8 × 16 MiB pending. A separate default-policy smoke
  run on the same random source (no `--checkpoint-bytes`, 1 GiB) completed
  with 8 checkpoints at about 1.77 GiB/s instead of stalling for 2 s after
  each 128 MiB.
- The error paths were also checked manually:
  - corrupted meta magic/checksum → refuses without `--overwrite`;
  - `.part` size different from `file_size` → refuses;
  - existing destination without `--overwrite` → refuses;
  - source identity (ino/dev/mtime/size) mismatch → refuses;
  - `--overwrite` discards incompatible/residual state and starts fresh.
- The receiver treats a chunk already marked in meta as idempotent: it discards
  the duplicate payload and replies `ACK_COMMIT` without rewriting.
- A separate manual ACK-loss test on the random source cleared one committed
  bit in the resume bitmap, then started the sender. The sender retransmitted
  chunk 0; the receiver discarded 16 MiB (`duplicate_bytes=16777216`) and ACKed
  it. The final output still matched the source hash, and all 64 chunk hashes
  remained distinct. This path is not part of the 9 measured runs because
  normal resume never sends committed chunks.

## Decision

- M3 checkpoint/resume is functionally accepted for the v0.1 prototype:
  commit ordering is data sync → atomic meta update → ACK, and recovery skips
  committed chunks without re-sending them.
- Keep the v0.1 defaults of 256 MiB / 2 s checkpoints and 2 in-flight chunks.
  The crash runs deliberately used a smaller 32 MiB checkpoint to make the
  crash window observable on a 1 GiB file; this is not a default change.
- Keep `m3-resume local --crash-at-percent` as a prototype fault-injection tool.
- Known prototype limitations:
  - The resume bitmap is printed on the `READY` line instead of the SSH JSON
    control protocol; M4 must move it into `config`.
  - Final replacement checks existence and calls `std::fs::rename`; it does not
    yet use `renameat2(RENAME_NOREPLACE)`.
  - The "crash after rename, before meta removal" branch is implemented but was
    not fault-injected in this run.
  - The ACK-loss discard path was checked manually; it should become an
    automated fault-injection case.
  - Per-chunk blocking ACK and the checkpoint coordinator are deliberately
    simple; M5 should profile whether batching/ACK pipelining is worthwhile.

## Follow-up

1. M4: wire the meta/bitmap into the SSH control protocol and the real binary.
2. Automate the ACK-loss case and add a fault point after rename and before
   meta removal.
3. Repeat with a 10 GiB source on disk and bare-metal 10/25/40GbE hardware.
4. In M5, profile the checkpoint cost and evaluate ACK batching / non-blocking
   commit notification.

## Raw-data integrity

- `meta.json` present: yes (includes `source_sha256`)
- `raw.jsonl` present: yes
- `runs.csv` present: yes
- All 9 measured runs `success=true`: yes
- All runs `output_size_ok=true`: yes
- All runs have the same full-file BLAKE3: yes
- All runs report 64 distinct chunk hashes for this source: yes
