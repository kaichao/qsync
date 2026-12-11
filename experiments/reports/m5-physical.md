# Experiment: M5 physical 10GE baseline

- **Status**: physical 10GE baseline complete. NAT/firewall validation is in
  `m5-nat.md`; ACK-loss/final-rename automation is in `m5-baseline.md`.
- **Date (UTC)**: 2026-12-11
- **Commit**: `7c2c5ff` (M4) plus uncommitted M5 changes, including the
  `renameat2` syscall portability fix
- **Build**: `rust:1.100.1`, target `x86_64-unknown-linux-musl`, static-pie
- **Config**: none; commands are recorded below
- **Raw results**: `experiments/results/m5-physical-20261211T135911Z/`
  (`meta.json`, `raw.jsonl`, `runs.csv`, `summary.json`, `iperf.json`,
  `pidstat-*.log`, and qsync client stderr logs)
- **Client**: `root@r01`, 10.255.11.1
- **Server**: `root@r02`, 10.255.11.2
- **Hosts**: CentOS Linux 7 (Core), kernel `3.10.0-957.el7.x86_64`, 24 vCPU,
  93 GiB RAM each; both `eno5` links are 10000Mb/s full duplex
- **Disk**: r02 `/data` 73T with 14T free; r02 `/` is full and was not used
- **Source**: 1 GiB and 10 GiB files from `/dev/urandom` on r01:
  - 1 GiB SHA-256 `191c01a139d6da724a4cdfb165fde743f73c5d538b2011f31d7c0cd17e6f971c`
  - 10 GiB SHA-256 `e553955b9e8fb228f7aba246ab57286b49bfd236d302b31f5e22553988f16358`
- **Port range**: `50000-50010`; iptables default ACCEPT on both hosts
- **qsync defaults**: 16 MiB chunks, 256 MiB / 2 s checkpoints, 2 in-flight
  chunks per worker
- **Runs**: 3 repeats for the main p8 points; p4/p16 and CPU samples are
  one-off supplementary points

## Hypothesis

- On the 10 GiB run, qsync should approach the 10GE line rate when the
  destination is tmpfs; if it is materially lower on `/data`, the target disk
  write path is the bottleneck.
- The 10GE NIC is a 10,000Mb/s link, so an iperf3 baseline near 1,120 MiB/s is
  the expected ceiling.
- CentOS 7 has glibc 2.17 and kernel 3.10; a static musl build plus direct
  `SYS_renameat2` should make the production binary runnable and preserve
  no-overwrite finalization.

## Variables

- Target backing: r02 `/data` (disk) or `/dev/shm` (tmpfs).
- File size: 1 GiB or 10 GiB.
- qsync `--parallel`: 8 for the main points; 4 and 16 as supplementary points.
- Fixed: chunk 16 MiB, port range 50000-50010, client r01, server r02, 10GE
  path, static binary.
- Measurement: qsync sender MiB/s and wall time, external SHA-256, iperf3,
  sequential `dd` baselines, and a pidstat sample for one p8 disk run.

## Commands

Build and deploy:

```bash
docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -e HTTP_PROXY=http://10.255.129.20:8118 \
  -e HTTPS_PROXY=http://10.255.129.20:8118 \
  -v "$PWD:/src" -v qsync-target:/target -w /src rust:1.100.1 \
  sh -c 'rustup target add x86_64-unknown-linux-musl &&
         CARGO_TARGET_DIR=/target cargo build --release -p qsync \
         --target x86_64-unknown-linux-musl'

scp tmp/qsync-musl root@r01:/root/qsync-m5/qsync
# r01 already trusts r02 for root SSH:
ssh root@r01 'scp /root/qsync-m5/qsync root@r02:/root/qsync-m5/qsync'
```

Main run shape:

```bash
ssh root@r01 '
  /root/qsync-m5/qsync send /root/qsync-m5/source-10g.bin \
    root@r02:/data/qsync-m5/dest-10g.bin \
    --parallel 8 --chunk-size 16MiB --port-range 50000-50010 \
    --remote-bin /root/qsync-m5/qsync'
```

The tmpfs point used `root@r02:/dev/shm/qsync-m5-dest-10g.bin`; the p4/p16
points only changed `--parallel`.

## Results

Medians of 3 successful runs; ranges are min–max.

| scenario | parallel | target | sender MiB/s | wall ms | hash match |
|---|---:|---|---:|---:|---|
| 1 GiB | 8 | r02 `/data` | 737.5 (706.3–742.1) | 1703 | 3/3 |
| 10 GiB | 8 | r02 `/data` | 750.3 (743.3–763.2) | 13977 | 3/3 |
| 10 GiB | 8 | r02 `/dev/shm` | 1119.3 (1115.2–1120.0) | 12066 | 3/3 |

Supplementary one-off points:

| point | sender MiB/s | wall ms |
|---|---:|---:|
| 10 GiB, `/data`, p4 | 664.9 | 16002 |
| 10 GiB, `/data`, p16 | 777.1 | 13483 |
| 64 MiB smoke, `/data`, p2 | 429.2 | 149 |

Baselines:

| baseline | result |
|---|---:|
| iperf3 3.1.7, 1 stream, r01→r02 | 1119.9 MiB/s |
| iperf3 3.1.7, 8 streams, r01→r02 | 1121.9 MiB/s |
| r02 `/data` `dd` write, 1 GiB, `conv=fdatasync` | 967.8 MiB/s |
| r01 source `dd` read, 1 GiB sample | 4551.3 MiB/s (page cache) |

The pidstat sample during the 10 GiB p8 disk run showed:

- client qsync: about 100% of one core, RSS 8.1–9.3 MiB;
- server qsync: about 100% of one core, RSS 9.4–10 MiB.

All main-table runs matched the source SHA-256, matched the source size, and
left no `.qsync.part`/`.qsync.meta`. The p4/p16 supplementary runs exited 0 and
produced the expected destination size; they were not separately hashed.

## Observations

- **10GE is saturated by tmpfs.** The tmpfs destination reaches 1119.3 MiB/s,
  essentially the 1121.9 MiB/s iperf3 ceiling. SSH control, framing, BLAKE3,
  ACK/commit and the blocking-thread data plane are not the limit at 10GE.
- **The `/data` disk path is the limit.** qsync writes to `/data` at about
  750 MiB/s, roughly 77% of the sequential `dd` write baseline (968 MiB/s).
  The 8 connections write interleaved chunk offsets and pay checkpoint
  `fdatasync`/meta commits, so the disk pattern is not the same as a sequential
  `dd`. p16 was only 777 MiB/s in one run; p4 was 665 MiB/s. There is no strong
  evidence to change the default parallel or add protocol batching from this
  data.
- **CPU is not saturated.** Both qsync processes stayed around one core on
  24-core hosts; RSS was under 10 MiB. The 10GE result is not CPU-limited.
- **1 GiB is short.** Its wall time includes SSH startup, receiver preparation
  and finalization; 64 MiB is more startup-dominated. The 10 GiB points are the
  meaningful throughput numbers.
- **CentOS 7 portability works.** The static musl binary runs on glibc 2.17.
  Kernel 3.10 supports `SYS_renameat2` (verified with a direct syscall test),
  and the receiver's final no-overwrite rename completed successfully.
  `libc::renameat2` was replaced with `libc::syscall(SYS_renameat2, ...)` so
  older glibc/musl builds link and run without the wrapper symbol.

## Decision

- The physical 10GE path is accepted for M5: qsync reaches line rate when the
  destination is not disk-bound, and 10 GiB completes with matching SHA-256.
- Keep the current defaults (8 connections, 16 MiB chunks, 256 MiB / 2 s
  checkpoint). The p16 single-run improvement is not enough to change them.
- Keep the `renameat2` syscall portability fix; direct syscall avoids the old
  glibc/musl link failure and preserves the existing no-overwrite behavior.
  `ENOSYS` now falls back to `hard_link` + `unlink`; filesystems without hard
  links must support `RENAME_NOREPLACE` natively.
- M5 is complete. The container NAT/firewall case is in `m5-nat.md`; the
  ACK-loss and final-rename automation is in `m5-baseline.md`.

## Static musl fallback deployment check (2026-12-11)

The `renameat2` fallback was built from the current working tree and deployed
to the same hosts:

```bash
docker run --rm -e RUSTUP_TOOLCHAIN=1.100.1 \
  -e HTTP_PROXY=http://10.255.129.20:8118 \
  -e HTTPS_PROXY=http://10.255.129.20:8118 \
  -e CARGO_TARGET_DIR=/target \
  -v "$PWD:/src" -v qsync-target:/target -w /src rust:1.100.1 \
  sh -c 'rustup target add x86_64-unknown-linux-musl &&
         cargo build --release -p qsync --target x86_64-unknown-linux-musl'
# binary: static-pie, 14.3 MiB
# sha256: 9ccabe5c4db0d57eebece7d97ad83b2f4cc8894757963b66095c542fb6c7ed65
```

It was copied to `/root/qsync-m5/qsync-fallback` on r01 and r02. Both checks
used a 256 MiB random source in `/dev/shm`, 4 MiB chunks, 4 connections and
port range `50000-50010`:

| check | result | SHA-256 |
|---|---|---|
| normal r01 -> r02 | 978.2 MiB/s, 0.262 s, no residual sidecars | match |
| forced `renameat2` ENOSYS on r02 | 1016.0 MiB/s, 0.252 s, no residual sidecars | match |

For the second check, a temporary C seccomp launcher installed a filter that
returns `ENOSYS` for `renameat2`, then executed the static qsync binary. The
launcher logged `qsync seccomp: renameat2 forced to ENOSYS`; the transfer still
completed, so the `hard_link` + `unlink` path finalized the file. This is a
functional check, not a throughput measurement; the 256 MiB transfer is
startup-dominated. Test files and the seccomp launcher were removed afterward;
the `qsync-fallback` binary remains on both hosts.

## Limitations

- Direct 10GE link, no NAT or firewall in the path; both iptables policies are
  ACCEPT. NAT/firewall was validated separately in a container router, not on
  these physical hosts.
- `dd` is a sequential 1 GiB zero-write baseline; qsync's 8-stream interleaved
  writes are a different disk access pattern.
- The tmpfs point uses r02 RAM as the destination; it isolates the network and
  protocol but is not a disk-throughput result.
- r02's root filesystem is full; all destination data used `/data`.
- CPU/RSS was sampled with pidstat at 1 s intervals for one p8 run, not a
  continuous profile.
- The static binary is a test artifact; the production build compatibility with
  older glibc is covered by the syscall change and the existing test suite, but
  not by a distro package matrix.
- The `ENOSYS` fallback was added after the original baseline. It was exercised
  on r02 with a seccomp wrapper forcing `renameat2` to return `ENOSYS`; r02's
  kernel natively supports the syscall, so this is not a test on a kernel that
  lacks it. The seccomp launcher was temporary and is not committed.

## Raw-data integrity

- `meta.json`, `raw.jsonl`, `runs.csv`, `summary.json` present: yes
- `iperf.json` and `pidstat-*.log` present: yes
- qsync client stderr logs present for all runs: yes
- Main-table runs `hash_match=true`: yes (3/3 for each point)
- Main-table runs with residual `.qsync.part`/`.qsync.meta`: none
