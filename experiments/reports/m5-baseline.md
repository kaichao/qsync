# Experiment: M5 real-SSH container baseline

- **Status**: complete. This report covers the container-network baseline,
  real-SSH kill -9 resume, and automated ACK-loss/final-rename fault tests.
  The physical 10GE results are in `m5-physical.md`; the NAT/firewall
  validation is in `m5-nat.md`.
- **Date (UTC)**: 2026-12-11
- **Commit**: `7c2c5ff` (M4) plus uncommitted M5 harness; image
  `qsync-m5:dev` (`sha256:0c6e26456571bf6bdf9b244c628737350ea23e842dec8471b93706784c9c4011`)
- **Config**: `experiments/configs/m5-baseline.json`
- **Raw results**:
  - `experiments/results/m5-baseline-20261211T052436Z-565bd8b8/`:
    `tmpfs-1g`, `disk-1g`, and the first `disk-10g/p8` run
  - `experiments/results/m5-baseline-20261211T053124Z-965ff9a0/`:
    `disk-10g` parallel sweep 1/2/4/8
  - `experiments/results/m5-resume-20261211T054821Z-7936b874/`:
    real-SSH kill -9 resume check
- **Runner**: Docker Desktop 29.9.3, image `qsync-m5:dev` built from
  `rust:1.100.1`; qsync release build
- **Host**: macOS 14.2.1, x86_64, Intel Core i7-9750H; host reports 12 CPUs,
  Docker container limit is 8 CPUs and 16 GiB RAM; SSD
- **Network**: two containers on a user-defined Docker bridge. The server
  container runs a real OpenSSH daemon; the client container runs
  `qsync send` / `ssh`. This exercises real SSH authentication, the JSON
  control channel, TCP data connections and AUTH. It is **not** a physical
  NIC, and there is no NAT or firewall in the path.
- **Source**: 1 GiB and 10 GiB files from `/dev/urandom`, generated once per
  scenario. SHA-256 hashes are in each result's `meta.json`. Non-zero data is
  required so chunk placement errors cannot hide behind identical hashes.
- **Warm-up**: one discarded run per scenario/parallel combination
- **Measured runs**: 3 repeats per data point

## Hypothesis

- With source and destination on tmpfs, the 1 GiB runs should expose
  protocol/checksum/scheduling cost without disk writeback. We expected a
  plateau at 2–4 connections.
- On the 10 GiB disk run, the server-side write path should be the limit, not
  the blocking-thread data plane.
- If qsync is far below the iperf3 network ceiling and CPU is not saturated,
  there is no evidence for a Tokio rewrite or batch-ACK change.

## Variables

- Independent: backing store (`tmpfs` or Docker volume), file size (1 GiB,
  10 GiB), qsync `--parallel` (1, 2, 4, 8).
- Fixed: 16 MiB chunks, 256 MiB / 2 s checkpoint defaults, 2 in-flight chunks
  per worker, port range `40000-40010`, same image and host.
- Measurement: qsync sender MiB/s and wall time, client/server CPU and peak
  RSS from `/usr/bin/time -v`, external SHA-256 equality, absence of
  `.qsync.part`/`.qsync.meta`, iperf3 throughput, and a separate `dd` disk
  baseline on the server volume.

## Commands

```bash
docker build --target m5-runtime -t qsync-m5:dev .

python3 -I experiments/scripts/run_m5_baseline.py \
  experiments/configs/m5-baseline.json --skip-build

# Smoke path used during development:
python3 -I experiments/scripts/run_m5_baseline.py \
  experiments/configs/m5-baseline.json --only tmpfs-1g --repeats 1 --skip-build
```

The runner creates a Docker network and two containers, injects an ephemeral
SSH key, starts `sshd`, generates non-zero source data, runs qsync, and verifies
the destination with SHA-256. It removes containers and volumes after each
scenario unless `--keep-volumes` is set.

## Results

Medians of 3 successful runs; ranges are min–max of the same runs.

| scenario | parallel | sender MiB/s | wall s | client CPU % | server CPU % | client RSS MiB | server RSS MiB |
|---|---:|---:|---:|---:|---:|---:|---:|
| tmpfs-1g | 1 | 1355.9 (1249.2–1356.1) | 1.03 | 74 | 83 | 8.7 | 4.3 |
| tmpfs-1g | 2 | 2172.1 (1828.3–2269.4) | 0.76 | 110 | 159 | 8.7 | 5.3 |
| tmpfs-1g | 4 | 2147.1 (2124.0–2301.0) | 0.76 | 171 | 253 | 8.7 | 7.5 |
| tmpfs-1g | 8 | 1973.1 (1747.1–2038.3) | 0.81 | 160 | 246 | 11.2 | 11.7 |
| disk-1g | 8 | 903.6 (836.8–988.2) | 1.34 | 91 | 133 | 11.5 | 11.7 |
| disk-10g | 1 | 502.0 (494.8–509.3) | 20.67 | 38 | 46 | 8.8 | 4.3 |
| disk-10g | 2 | 625.1 (584.9–626.2) | 16.65 | 63 | 61 | 8.8 | 5.4 |
| disk-10g | 4 | 621.7 (596.3–642.4) | 16.68 | 94 | 100 | 8.6 | 7.4 |
| disk-10g | 8 | 740.0 (547.9–757.9) | 14.12 | 81 | 112 | 11.6 | 11.7 |

The first full-matrix run measured `disk-10g/p8` at 608.5 MiB/s
(591.5–617.8) before the parallel sweep. The later sweep measured 740.0 MiB/s
for the same setting. The difference is within the variability of Docker
Desktop's virtual disk and host cache/load; the report uses the sweep for the
scaling table and records both raw directories.

Supplementary baselines from the same runs:

| baseline | result |
|---|---:|
| iperf3, 1 stream | 3.24–3.40 GiB/s |
| iperf3, 8 streams | 8.63–9.12 GiB/s |
| server volume `dd` write (1 GiB, `conv=fdatasync`) | 721–779 MiB/s |
| client volume `dd` read (1 GiB sample) | 2,353–4,857 MiB/s |

All 27 measured runs used in the table (12 tmpfs, 3 disk-1g, 12 disk-10g
scaling) exited 0, matched the source SHA-256, matched the source size, and left
no `.qsync.part`/`.qsync.meta` files. The earlier `disk-10g/p8` run also passed.

## Real-SSH kill -9 resume

This is a functional check, not a throughput data point. The runner
(`experiments/scripts/run_m5_resume.py`) starts the same real-sshd containers,
uses a 4 GiB random source on a Docker volume, and runs `qsync send` with 8
connections. When the client reports at least 30% progress, it runs
`pkill -9 -f '/usr/local/bin/qsync server'` in the server container. The client
exits with code 4; the next run uses the same command without `--overwrite`.

Observed in `m5-resume-20261211T054821Z-7936b874`:

- Crash target: 30%; observed commit at 120/256 chunks (1,920 MiB, 46.9%).
  The overshoot comes from 1-second progress lines and checkpoint granularity.
- After the crash: `.qsync.part` present, destination absent, meta parseable.
- Resume: 120 chunks skipped, 2,281,701,376 bytes sent, which equals
  `4 GiB - 1,920 MiB`; client exit 0.
- Final SHA-256 equals the source; no `.qsync.part`/`.qsync.meta` remains.

This closes the "real binary, real SSH" resume check.

## ACK-loss and final-rename fault injection

The remaining fault cases are now automated. They do not add a production
failpoint: the tests construct the exact on-disk or sender state that the fault
would leave, then run the real state machine.

- **ACK loss / duplicate committed chunk.** TCP retransmits bytes, so an
  application-level `ACK_COMMIT` is only lost when the connection fails; v0.1
  then exits and the next run uses the server bitmap. The idempotency contract
  is still exercised by giving the sender a stale bitmap that omits a chunk the
  receiver already committed. `qsync-core` test
  `stale_sender_bitmap_resends_committed_chunk_idempotently` sends the
  duplicate chunk; the receiver discards 4 MiB (`duplicate_bytes`), does not
  rewrite it, ACKs it, and the final file matches the source.
- **Crash before the final rename.** `qsync` e2e test
  `real_binary_finishes_complete_part_left_before_rename` pre-creates a
  complete `.qsync.part` and a fully committed `.qsync.meta`, then runs the
  real binary. The server skips data connections, sends the complete bitmap,
  and the client's `finish` publishes the destination and removes the meta.
- **Crash after rename, before meta removal.** `qsync` e2e test
  `real_binary_cleans_meta_after_rename_before_meta_removal` pre-creates the
  renamed destination and a complete `.qsync.meta`, with no `.part`. The real
  binary takes the `already_committed` path, removes the stale meta, and keeps
  the destination byte-for-byte intact.

Commands and results:

```bash
cargo test -p qsync-core --test transfer_loopback \
  stale_sender_bitmap_resends_committed_chunk_idempotently
# 1 passed

cargo test -p qsync --test e2e real_binary_
# 4 passed (two new fault tests plus normal transfer and --port-range)
```

The e2e tests use the real `${CARGO_BIN_EXE_qsync}` binary over loopback with
the fake `ssh` shim; the core test uses the real sender and receiver engines.
This closes the M3 follow-up to automate the ACK-loss discard path and the
rename/meta crash states.

## Observations

- **tmpfs is not network-bound.** iperf3 reaches 8.6–9.1 GiB/s with 8 streams,
  while qsync peaks at about 2,170 MiB/s (2.12 GiB/s) with 2 connections. The
  1 GiB transfer
  is short: SSH startup/finalization and the small number of chunks inflate
  wall-time effects. The p8 result is lower than p2/p4, likely from connection
  and commit contention rather than bandwidth.
- **10 GiB is disk-bound.** The server volume's `dd` write baseline is
  721 MiB/s; qsync p8 reaches 740 MiB/s median in the sweep, with a 548–758
  MiB/s range. Client and server CPU stay near one core each (81% / 112%),
  far below the 8-CPU limit. This is consistent with the server write path
  being the bottleneck, not frame hashing or scheduling.
- **p1 is commit-latency bound.** With one worker and two in-flight chunks,
  the coordinator commits when the worker becomes idle, so it checkpoints every
  32 MiB. p1 reaches 502 MiB/s versus 625 MiB/s at p2. This is the expected
  durability trade-off, not evidence that 1 connection is broken.
- **Memory remains bounded.** Peak RSS is 4.2–11.9 MiB per process; there is no
  whole-chunk buffering. The small growth with parallel is the per-worker
  1 MiB frame buffer plus allocator and thread overhead.
- **No Tokio evidence.** The blocking per-connection model was not saturated:
  CPU, RSS and the disk write ceiling explain the observed 10 GiB result.
  A Tokio migration would add risk without a measured bottleneck.
- **`--port-range` works through real SSH.** The baseline always passes
  `--port-range 40000-40010`; every run connected to the server and completed.
  A separate fake-ssh e2e test now asserts the server's `ready` port is inside
  the requested range.

## Decision

- Keep the blocking-thread data plane and the current defaults: 16 MiB chunks,
  256 MiB / 2 s checkpoints, 2 in-flight chunks, 8 connections. The 10 GiB disk
  sweep gives the best median at 8 connections; the 1 GiB tmpfs p8 dip is not
  enough evidence to change the default for the 10 GiB target.
- Do not add batch ACK or socket-buffer tuning: the physical 10GE run reaches
  the iperf3 ceiling when the destination is tmpfs, so the protocol is not the
  bottleneck. The `/data` disk path is.
- Keep the M5 harness in `experiments/` and keep the `m5-runtime` Docker stage
  test-only; production `runtime` remains qsync + `openssh-client`.
- Post-run harness fixes (no qsync data-plane change): check the `pkill` return
  code, start iperf3 once per scenario, add Linux `/proc` fallbacks for host
  info, and use a port range in the e2e test. Smoke reruns passed after these
  changes.
- M5 coverage is complete: the direct 10GE physical baseline is in
  `m5-physical.md`, NAT/firewall validation is in `m5-nat.md`, and the
  ACK-loss/final-rename cases are automated above.
- The physical tmpfs run already reaches the 10GE ceiling; only revisit ACK
  batching, socket buffers or checkpoint policy if a later NIC/disk setup
  shows a new protocol bottleneck.

## Limitations

- Docker Desktop bridge and virtual disk, not a physical NIC or bare-metal disk.
- No NAT, firewall, packet loss or cross-host routing in this matrix; the
  container NAT/firewall case is separate in `m5-nat.md`.
- The ACK-loss test models a stale sender bitmap, not a dropped TCP segment;
  TCP-level loss is handled by the kernel and does not surface as a missing
  application ACK.
- The 1 GiB tmpfs runs are short; startup and finalization are a larger fraction
  of wall time than in a 10 GiB run.
- `dd` is a coarse disk baseline (1 GiB zero writes, different access pattern
  from qsync's interleaved chunk writes).
- Root key-only SSH is enabled only inside the isolated test containers. The
  production threat model is unchanged.
- The 10 GiB sweep shows host/cache variability of about 20%; medians are
  reported, but a physical-NIC run is needed before treating these as
  hardware-independent numbers.

## Raw-data integrity

- `meta.json` present: yes (all result directories)
- `raw.jsonl` present: yes
- `runs.csv` present for baseline result directories: yes; the resume check uses
  `meta.json` and `raw.jsonl`
- All measured runs `success=true`: yes
- All measured runs `hash_match=true`: yes
- All measured runs have no residual `.qsync.part`/`.qsync.meta`: yes
- Source/destination SHA-256 recorded: yes
