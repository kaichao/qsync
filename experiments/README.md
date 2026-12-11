# qsync experiments

This directory is for reproducible, experiment-driven performance work. It is
not part of the release build.

## Layout

```text
configs/   committed parameter files (JSON)
scripts/   runners and collectors
results/   raw results (gitignored, one directory per run)
reports/   committed summaries and conclusions
```

## Rules

1. Change one variable at a time; keep everything else fixed.
2. Record the exact commit, rustc/cargo versions, host, kernel, CPU, NIC, disk,
   file path/size, command line and config.
3. Run each data point at least 3 times; report median plus min/max.
4. Keep raw JSONL/CSV in `results/<experiment>-<timestamp>/`; keep the summary
   and conclusion in `reports/<experiment>.md`.
5. State the hypothesis before running; state whether it was supported after.
6. Do not edit code and experiment config in the same commit.
7. Large test files are generated into `testdata/`; never commit them.

## M1

Generate a file and run the connection sweep:

```bash
./scripts/gen-testdata.sh 1G testdata/test-1G.bin
docker build --target m1-runtime -t qsync-m1:dev .
python3 experiments/scripts/run_m1_sweep.py \
  experiments/configs/m1-connections.json --runner docker
```

The runner uses `cargo` when available, otherwise falls back to Docker. It can
be forced with `--runner cargo|docker`. The Docker path mounts the source file's
parent directory read-only at `/data` and runs the `m1-tcp` entrypoint.

The runner writes `meta.json`, `raw.jsonl` and `runs.csv` under
`experiments/results/`, and prints the result directory.

## M2

M2 compares the raw M1 TCP path against the framed/checksummed M2 path in the
same session:

```bash
docker build --target proto-runtime -t qsync-proto:dev .
python3 experiments/scripts/run_m2_compare.py \
  experiments/configs/m2-compare.json --skip-build
```

Both implementations run from `qsync-proto:dev` with the source mounted at
`/data:ro`. The script runs M1 and M2 interleaved so host load affects both
sides similarly. M2's `local` wall time includes post-transfer hash
verification; use the sender/receiver throughput fields, not `wall_ms`, for the
comparison.

The configs request one discarded warm-up pass (`warmup`). Use the tmpfs config
when measuring protocol/checksum overhead; it copies source and output into
RAM-backed mounts so disk writeback does not dominate:

```bash
python3 experiments/scripts/run_m2_compare.py \
  experiments/configs/m2-compare-tmpfs.json --skip-build
```

M2-only tuning of the in-flight window and local verification:

```bash
python3 experiments/scripts/run_m2_tune.py \
  experiments/configs/m2-tune-tmpfs.json --skip-build
```

The tuning runner records sender throughput and total process wall time. The
in-flight default stays 2; larger windows are prototype-only experiments
because they increase the uncommitted rework window.

## M3

M3 runs kill -9 at 10%, 50% and 90% progress, then resumes and verifies the
final file hash:

```bash
docker build --target m3-runtime -t qsync-m3:dev .
dd if=/dev/urandom of=testdata/test-1G-random.bin bs=1m count=1024 conv=fsync
python3 -I experiments/scripts/run_m3_resume.py \
  experiments/configs/m3-resume.json --skip-build
```

The random source is intentional: all-zero data gives identical chunk hashes,
so the chunk-hash check would not catch wrong chunk placement.

Each measured run uses a fresh tmpfs output. The runner records committed
chunks/bytes at the crash, resumed chunks, resent bytes, checkpoint count and
wall time in `meta.json`, `raw.jsonl`, `runs.csv` and `summary.json`. The
experiment checks correctness and recovery, not peak throughput. Results are in
`reports/m3-resume.md`.

## M4

M4 的验收以真实二进制为主，不再新增原型：

```bash
cargo test --workspace
```

`crates/qsync/tests/e2e.rs` 用本地 fake `ssh` 透传远端 `qsync server --stdio`，
然后走真实 TCP 数据面。手工崩溃/续传和错误码验证见
`reports/m4-ssh-integration.md`；真实 SSH/网卡实验留到 M5。

## Report template

Copy `reports/TEMPLATE.md` to `reports/<experiment>.md` and fill it in after the
run. Link the raw result directory and the config that produced it.
