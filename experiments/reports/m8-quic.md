# Experiment: M8 QUIC vs TCP data plane under WAN emulation

- **Status**: complete. All pre-registered cells and the BBR2 diagnostic ran.
- **Date (UTC)**: 2026-12-12
- **Build**: qsync v0.1.0 release binary for the TCP arms; `m8-quic` prototype
  built with Rust 1.100.1, quiche 0.30.1 (BoringSSL 5.6.1), static-pie gnu
  (`+crt-static`) so it runs on CentOS 7 userlands.
- **Config**: `experiments/configs/m8-quic.json`
- **Raw results**: `experiments/results/m8-quic/` on the dev machine
  (timestamped `results-*.csv`); not committed.
- **Hosts**: r01 and r02, Intel Xeon Silver 4116 @ 2.10 GHz, 24 vCPU, 93 GiB
  RAM, `eno5` 10000 Mb/s full duplex. r01 runs kernel
  `5.4.17-2136.338.4.2.el7uek` (BBR available); r02 runs
  `3.10.0-957.el7.x86_64` (CUBIC only, no UDP GSO/GRO).
- **Source/target**: `/dev/shm/m8/` on both hosts (tmpfs).
- **Ports**: qsync TCP 41000; QUIC UDP 4433.

## Hypothesis

- On an old-kernel sender without BBR, user-space QUIC with a modern
  congestion controller (quiche's BBRv2) should recover most of the throughput
  that kernel CUBIC loses under WAN loss.
- On a new-kernel sender, kernel TCP+BBR is the baseline; QUIC can only be
  justified if user-space overhead does not erase the gain.
- On a 10GE LAN without loss, user-space QUIC without UDP GSO/GRO should be
  much slower than kernel TCP; LAN should keep TCP.

Pre-registered thresholds (fixed before the runs):

- **G1**: r02→r01, 100 ms, 0.1% loss, 10 GiB: QUIC+BBR ≥ 40 MiB/s and ≥ 4×
  TCP+CUBIC.
- **G2**: r01→r02, 100 ms, 0.1% loss: QUIC+BBR ≥ 85% of TCP+BBR.
- **G3**: LAN 10GE: QUIC+BBR ≥ 50% of TCP+BBR.
- G1+G2 pass → QUIC data plane worth implementing; G1 passes, G2 fails →
  old-kernel WAN only; G1 fails → drop QUIC.

## Emulation and fairness

- netem is attached to the **sender's** `eno5` egress inside a `prio` band;
  u32 filters map both TCP dport 41000 and UDP dport 4433 to the same netem
  band. SSH control traffic is not shaped. As in M7, the qdisc limit is
  100000 packets, and the reverse direction (ACKs) is unshaped for both
  transports.
- The runner raises `net.core.rmem_max`/`wmem_max` to 32 MiB and the
  prototype sets 32 MiB `SO_RCVBUF`/`SO_SNDBUF`, so UDP socket buffers do not
  cap the BDP.
- Both endpoints use the same 56 B qsync frame format and BLAKE3-256 frame
  checksum, so application CPU work is comparable to the TCP data plane.
- The prototype sends on one QUIC connection with 8 bidirectional streams
  (round-robin 1 MiB frames); congestion control is per connection. This is
  the natural QUIC mapping and differs from qsync's eight independent TCP
  connections; it is a deliberate part of the comparison (shared CC vs. per
  connection CC).
- The client batches up to 64 received datagrams before sending, so one ACK
  frame covers several packets. Without batching, a one-packet-per-loop
  event loop limited the 10GE LAN run to 27.7 MiB/s; after batching the same
  cell reached 206 MiB/s, so batching is required for a fair test.
- quiche's default `max_outstanding_sent_packets` (22,000) is below the
  1 Gbps × 100 ms BDP once BBR grows the window; a no-loss run closed with
  `PROTOCOL_VIOLATION: too many outstanding sent packets`. The prototype
  raises the limit to 1,000,000; the affected cell was rerun with the fixed
  build. All other cells completed under the default limit.
- The prototype is experiment-only: no resume, meta, checkpoint, or SSH
  control plane. It measures transport throughput, not the product path.

## Prototype

`prototypes/src/bin/m8_quic.rs` (feature `m8`, kept out of default and
release builds):

- quiche 0.30.1 `bbr` maps to its BBRv2/gcongestion implementation; strings
  `cubic` and `reno` are also available. Kernel BBR is BBRv1, so the CC
  implementations are not identical.
- One QUIC connection, N=8 bidirectional streams; frames are taken from a
  global 1 MiB frame sequence and assigned round-robin to streams.
- Server writes payloads at their frame offsets (`pwrite`), checks BLAKE3
  frame checksums, and sends a 2-byte `OK` on a server-initiated uni stream
  after all expected bytes arrive; the client exits on `OK`.
- `--bbr-startup-loss-count` exposes one experimental BBR2 parameter for the
  diagnostic arm only; default runs use library defaults.

## Results

### Decisive cells (10 GiB, 1 Gbps cap, 100 ms RTT, 0.1% loss)

| Direction | Transport | MiB/s | Client CPU (% of one core) |
|---|---|---:|---:|
| r01→r02 (new-kernel sender) | TCP+BBR | 105.0 | 12.1 |
| r01→r02 (new-kernel sender) | QUIC+BBR | 65.8 | 39.4 |
| r02→r01 (old-kernel sender) | TCP+CUBIC | 8.0 | 2.3 |
| r02→r01 (old-kernel sender) | QUIC+BBR | 65.5 | 73.4 |

### LAN (10GE, no netem, 1 GiB, n=3, median/min/max)

| Transport | MiB/s | min | max |
|---|---:|---:|---:|
| TCP+BBR | 1093.4 | 1092.8 | 1105.2 |
| QUIC+BBR | 202.0 | 176.3 | 209.7 |

### New-kernel sender (r01→r02, 1 GiB, 1 Gbps cap, n=3 medians)

| Case | TCP+BBR | QUIC+BBR | TCP+CUBIC |
|---|---:|---:|---:|
| 0 ms, no loss | 113.9 | 88.9 | — |
| 100 ms, no loss | 97.2 | 94.4 | — |
| 100 ms, 0.1% loss | 95.4 | 64.9 | 10.1 |
| 200 ms, 0.1% loss | 66.6 | 40.5 | — |
| 100 ms, 1% loss | 86.7 | 54.3 | — |

### Old-kernel sender (r02→r01, 1 GiB, 1 Gbps cap)

| Case | TCP+CUBIC | QUIC+BBR | QUIC+CUBIC |
|---|---:|---:|---:|
| 0 ms, no loss (n=3 median) | 113.8 | 101.4 | 111.5 |
| 100 ms, no loss (n=3 median) | 41.5 | 92.6 | — |
| 100 ms, 0.1% loss (n=3 median) | 6.7 | 63.1 | 24.7 |
| 100 ms, 1% loss (n=1) | 1.8 | 49.8 | — |
| 100 ms, burst gemodel 1%+25% (n=1) | 1.2 | 41.4 | — |

### Diagnostic: BBR2 startup-loss exit (r01→r02, 1 GiB, 100 ms, 0.1% loss)

| Variant | MiB/s |
|---|---:|
| default BBR2 | 64.9 (n=3 median) |
| `--bbr-startup-loss-count 100000` | 65.4 (n=1) |

Raising the startup loss count that ends BBRv2 startup has no effect, so the
0.1%-loss gap is steady-state BBRv2 loss handling (bw_lo/inflight_lo or Reno
coexistence), not an early startup exit.

### Recheck (final binary)

The parity cell was rerun with the final prototype (outstanding-packets fix
and diagnostics): QUIC+BBR 64.6 MiB/s (63.2-64.7, n=3) versus TCP+BBR 96.7
(94.2-97.1, n=3), i.e. 67%. This reproduces the matrix result; the gap is
not an artifact of the first build.

## Observations

1. **G1 passes.** With an old-kernel sender (no kernel BBR), QUIC+BBR
   delivers 65.5 MiB/s on the decisive 10 GiB cell versus 8.0 MiB/s for
   TCP+CUBIC — 8.2×, and above the 40 MiB/s threshold. The gap widens at 1%
   loss: 49.8 vs 1.8 MiB/s (27.7×, 1 GiB). The "user-space congestion control
   escapes the old kernel" effect is real.
2. **G2 fails.** On a new-kernel sender, default quiche BBRv2 reaches only
   65-66 MiB/s at 0.1% loss versus 95-105 MiB/s for TCP+BBR (63-68%). With
   no loss, both reach ~94-97 MiB/s; the gap appears when loss is introduced
   (94.4 → 64.9 at 0.1%; 54.3 at 1%). Raising the BBR2 startup loss count
   does not change it (65.4 vs 64.9), so the difference is steady-state
   BBRv2 loss handling, not raw user-space packet processing or an early
   startup exit.
3. **G3 fails.** On the 10GE LAN, QUIC is 202 MiB/s versus 1094 MiB/s for
   kernel TCP (18%). Without UDP GSO/GRO and in a single user-space loop,
   QUIC pays a large per-packet cost; LAN keeps TCP.
4. **CPU is not the limiter on the WAN cells.** The decisive forward QUIC run
   used 39% of one core; the reverse (old-kernel) run used 73%. Kernel
   TCP+BBR used 12% in the forward cell (CUBIC's 2.3% reflects its collapsed
   rate). QUIC's CPU cost per GiB is about 3× TCP+BBR in the forward cell and
   close to one core on the old-kernel sender, but it is not CPU-bound at
   1 Gbps on these hosts.
5. **Old-kernel CUBIC collapses as expected.** 8.0 MiB/s at 0.1% loss on
   10 GiB; the 1 GiB median is 6.7 MiB/s. Kernel CUBIC also loses about half
   its no-loss throughput at 100 ms RTT on the 3.10 sender (41.5 vs 113.8 at
   0 ms), while QUIC+BBR keeps 92.6 MiB/s at 100 ms.
6. **BBR2 is loss-graded, not loss-insensitive.** On the new-kernel path,
   QUIC throughput falls 94.4 → 64.9 → 54.3 MiB/s at 0% → 0.1% → 1% loss,
   while kernel BBRv1 stays at 97.2 → 95.4 → 86.7. This is the main reason
   G2 fails.

## Decision

The pre-registered matrix gives **G1 pass, G2 fail, G3 fail**: introduce
QUIC only as a conditional path for senders that cannot enable kernel BBR;
keep TCP+BBR on the target platform (Rocky Linux 9+, kernel 5.14+) and on the
LAN. For v0.1.x this means no QUIC implementation — the target platform
always has BBR, and default quiche BBRv2 is worse than TCP+BBR on lossy
paths. A future QUIC data plane is justified only if the actual deployment
cannot enable BBR and shows CUBIC collapse, and then it must budget for the
higher CPU cost and validate the chosen QUIC stack's loss behavior.

## Limitations

- netem is synthetic: no real cross-site path, middleboxes, or UDP
  blocking/QoS; deployability on the target WAN is not measured.
- One emulated profile (1 Gbps, 100/200 ms, uniform and gemodel loss); no
  high-bandwidth WAN or 25/40/100GE paths.
- One QUIC stack and one CC implementation: quiche 0.30.1 BBRv2
  (`gcongestion`). Kernel BBR is BBRv1; the comparison is
  implementation-to-implementation, not CC-family-to-CC-family.
- The prototype is single-threaded and one connection; a production data
  plane could use multiple threads/connections and GSO where the kernel
  supports it. The old-kernel path (3.10) lacks UDP GSO/GRO, which is part
  of the measured scenario.
- The TCP arms use qsync's chunk-level ACK/checkpoint model; the QUIC arm has
  no resume or checkpoint overhead. This slightly favors QUIC on the
  application side.
- The startup-loss diagnostic is a single run. BBRv2's other loss-response
  parameters (bw_lo/inflight_lo, Reno coexistence) were not swept.

## Change log

- 2026-12-12: build spike (dynamic gnu fails on CentOS 7; static-pie works);
  prototype and runner; loopback SHA-256 check; LAN, new-kernel and
  old-kernel pilots; decisive 10 GiB cells; batch/poll and
  outstanding-packets fixes; fast-cell matrix; old-kernel 0.1%/1%/burst
  cells; BBR2 startup-loss diagnostic; parity recheck with the final binary
  (64.6 vs 96.7 MiB/s). Verdict: G1 pass, G2/G3 fail.
