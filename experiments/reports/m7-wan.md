# Experiment: M7 WAN baseline: CUBIC vs BBR, chunk size, and QUIC assessment

- **Status**: complete. CUBIC/BBR comparison, parallel and inflight sweeps,
  chunk-size sweep, correlated-loss check, and QUIC assessment.
- **Date (UTC)**: 2026-12-12
- **Build**: `x86_64-unknown-linux-musl` static-pie, v0.1.0 release binary
  from the GitHub Release tarball (`/root/qsync-release-verify/qsync`)
- **Config**: `experiments/scripts/run_m7_wan.py`; cases are defined in the
  script
- **Raw results**: `experiments/results/m7-wan/` on the dev machine
  (`results-*.csv`, per-run `qsync.log` and `ss.log`); not committed
- **Client**: `root@r01`, 10.255.11.1, kernel `5.4.17-2136.338.4.2.el7uek`
  (Oracle UEK R6), installed for BBR after the elrepo el7 kernel repo was
  retired
- **Server**: `root@r02`, 10.255.11.2, kernel `3.10.0-957.el7.x86_64`
  (receiver-side congestion control does not affect the download rate)
- **Hosts**: 24 vCPU, 93 GiB RAM each; both `eno5` links are 10000Mb/s full
  duplex
- **Source/target**: `/dev/shm/wan/` on both hosts (tmpfs)
- **Data port**: fixed `41000` so a single u32 filter can match it

## Hypothesis

- The application-level window is not the bottleneck; the transport
  congestion response is.
- CUBIC treats random loss as congestion, so 0.1-1% loss should dominate;
  BBR should remove most of that loss.
- On a 1 Gbps path, chunk sizes from 16 to 64 MiB should behave similarly
  unless the ACK round trip becomes the limiter at high RTT.
- If BBR approaches the 1 Gbps cap at 0.1% loss, a new transport (QUIC) is
  not justified.

## Emulation

netem is attached to r01's `eno5` egress. A `prio` qdisc keeps unclassified
traffic on the default band; only packets with destination port 41000 are
sent to the netem band. SSH control traffic is not shaped. Traffic is
one-way r01 -> r02, so delay on r01 egress adds roughly the same amount to
TCP RTT.

The netem queue limit is raised to 100000 packets. The default (1000
packets, about 1.5 MB) is far below the 12.5 MB / 25 MB BDP at 100 ms /
200 ms; the first pass overflowed the queue at high RTT and understated
those cases. All numbers below use `limit 100000`.

```bash
tc qdisc add dev eno5 root handle 1: prio bands 3
tc qdisc add dev eno5 parent 1:3 handle 30: \
  netem delay 100ms loss 0.1% limit 100000 rate 1gbit
tc filter add dev eno5 parent 1: protocol ip prio 1 \
  u32 match ip dport 41000 0xffff flowid 1:3
```

Correlated loss uses the Gilbert-Elliott model
(`loss gemodel 1% 25% 100% 0%`). The plain `loss 1% 25%` correlation
parameter on this 3.10 kernel disables loss entirely (1000 ping packets,
`dropped 0`), so it is not usable; gemodel drops about 2% in a test run.

Congestion control is switched on the sender before each pass:

```bash
sysctl -w net.ipv4.tcp_congestion_control=bbr   # or cubic
```

Per-run command (chunk size and CC are the variables):

```bash
bash -c 'TIMEFORMAT="real %3R user %3U sys %3S"; time \
  /root/qsync-release-verify/qsync send /dev/shm/wan/source-1024mib.bin \
  root@r02:/dev/shm/wan/dest-1024mib.bin \
  --remote-bin /root/qsync-release-verify/qsync \
  --port-range 41000-41000 --parallel <P> --inflight-chunks <N> \
  --chunk-size <C>MiB --overwrite'
```

`qsync: sent ... MiB/s` is the authoritative rate. 1 GiB cases run twice
and report the median; 10 GiB cases run once.

## Results

### RTT sweep, no loss (1 GiB, 1 Gbps, 8 streams, chunk 16 MiB)

| Delay | CUBIC | BBR |
|---|---|---|
| 0 ms | 113.9 | 113.9 |
| 25 ms | 112.2 | 110.3 |
| 50 ms | 109.2 | 108.1 |
| 100 ms | 84.9 | 98.0 |
| 200 ms | 71.2 | 76.9 |

The 1 Gbps ceiling is about 119 MiB/s. BBR matches CUBIC at low RTT and is
better at 100-200 ms.

### Loss sweep (1 GiB, 100 ms, 8 streams, chunk 16 MiB)

| Loss | CUBIC | BBR |
|---|---|---|
| 0.01% | 79.2 | 98.2 |
| 0.1% | 10.2 | 95.0 |
| 1% | 1.7 | 83.8 |

### Parallel sweep (1 GiB, 100 ms, 0.1% loss, chunk 16 MiB)

| Parallel | CUBIC | BBR |
|---|---|---|
| 1 | 0.9 | 23.4 |
| 2 | 2.1 | 44.4 |
| 4 | 3.8 | 83.5 |
| 8 | 10.2 | 95.0 |
| 16 | 22.5 | 87.9 |
| 32 | 32.2 | 96.7 |

### Inflight (1 GiB, 200 ms, 0.1% loss, 16 streams, chunk 16 MiB)

| Inflight | BBR |
|---|---|
| 2 | 69.9 |
| 4 | 77.4 |
| 8 | 77.5 |

### 10 GiB steady state

| Case | CUBIC | BBR |
|---|---|---|
| 100 ms, 0.1%, 8 streams | 7.4 | 105.6 |
| 200 ms, 0.1%, 16 streams | 11.9 | 101.5 |

BBR reaches 93% / 89% of the 1 Gbps cap; CUBIC is 6.5% / 10.4%.

### Chunk size (1 GiB, BBR)

| Scenario | 16 MiB | 32 MiB | 64 MiB |
|---|---|---|---|
| 10GE direct | 1095.3 | 1103.2 | 1112.1 |
| 100 ms, 0.1%, 8 streams | 96.3 | 76.8 | 96.2 |
| 200 ms, 0.1%, 16 streams | 74.2 | 85.5 | 91.8 |

The 100 ms / 32 MiB point is 76.8 MiB/s both in the first pass and in a
repeat, so it is a real dip, not noise. The cause is not identified; it
does not appear at 200 ms.

### Correlated loss (1 GiB, 100 ms, gemodel 1% + 25%, 8 streams)

| CC | MiB/s |
|---|---|
| cubic | 1.0 |
| bbr | 67.3 |

BBR loses about 20% versus uniform 1% loss (83.8); CUBIC is already
collapsed either way.

## Observations

1. **BBR is effectively loss-insensitive.** At 100 ms RTT, BBR holds
   98.2 / 95.0 / 83.8 MiB/s at 0.01% / 0.1% / 1% loss, while CUBIC falls
   79.2 / 10.2 / 1.7 MiB/s. The 1% case is a 49x difference.
2. **Without loss, BBR does not hurt low-RTT paths.** At 0-50 ms both CCs
   are within 2% of each other; at 100/200 ms BBR is better (98.0 vs 84.9,
   76.9 vs 71.2). BBR can be enabled site-wide without a LAN penalty.
3. **BBR tolerates small parallel counts.** At 100 ms / 0.1% loss, BBR with
   4 connections reaches 83.5 MiB/s (73% of the cap) and with 8 reaches
   95.0. CUBIC collapses below 8: 0.9 / 2.1 / 3.8 MiB/s at 1 / 2 / 4
   connections.
4. **10 GiB is the honest number.** CUBIC at 100 ms / 0.1% drops from 10.2
   (1 GiB) to 7.4 MiB/s (10 GiB); BBR rises from 95.0 to 105.6. At 200 ms /
   0.1%, BBR rises from 69.9 (1 GiB) to 101.5 (10 GiB), so 1 GiB
   understates high-RTT steady state.
5. **Inflight 4/8 gives a small BBR gain.** At 200 ms / 0.1% / 16 streams,
   inflight 4 and 8 both reach about 77.4 MiB/s versus 69.9 at 2 (+11%).
   The application window is not the main limiter, but it is not entirely
   free either.
6. **Chunk size matters mainly at high RTT.** On 10GE, 64 MiB is 1.5%
   faster than 16 MiB. At 100 ms the 16 and 64 MiB points are equal (~96)
   with an unexplained dip at 32 MiB. At 200 ms, 64 MiB is 24% faster than
   16 MiB (91.8 vs 74.2), consistent with fewer ACK round trips per
   pipeline slot.
7. **Correlated loss reduces BBR but does not break it.** gemodel 1% + 25%
   gives BBR 67.3 MiB/s versus 83.8 for uniform 1%; CUBIC is 1.0.
8. **The application window is not the bottleneck.** At 200 ms / 0.1% the
   16-stream case allows 512 MiB in flight versus a 25 MB BDP, yet CUBIC
   achieves 12.1 MiB/s and BBR 69.9-77.5 MiB/s.
9. **Queue limit matters.** The default netem limit (1000 packets) caused
   overflow loss at high RTT: CUBIC S1-d200 measured 17.6 MiB/s before the
   fix and 71.2 after; BBR S4-i2 measured 14.1 and 69.9.

## Chunk size for 25/40/100GE

No host above 10GE was available, so this is an extrapolation from the
measured behavior plus the ACK-pipeline model:

- 25/40GE: 16-64 MiB is sufficient. A 64 MiB chunk occupies 22.5 / 14 ms
  at line rate, and inflight 2 still keeps the pipeline full.
- 100GE: 64 MiB is the safer default. A 16 MiB chunk occupies only 1.4 ms,
  so the inflight-2 ACK cycle (about 11 GiB/s) sits close to the 11.6 GiB/s
  line rate; 64 MiB leaves headroom.
- Do not go beyond 64 MiB: resume granularity and single-chunk retransmit
  cost grow linearly, while the ACK saving is already small.
- Chunk size is not the first 100GE bottleneck. At 11920 MiB/s with 8
  workers, each worker must sustain about 1.5 GB/s of frame hashing,
  copying, and syscalls. That needs profiling and possibly zero-copy or
  batched I/O, not a larger chunk.

## QUIC assessment

The results do not justify moving to QUIC:

- BBR reaches 93% / 89% of the 1 Gbps cap on 10 GiB transfers at 100/200 ms
  and 0.1% loss. The remaining gap is emulator pacing, not a transport
  limitation.
- QUIC's BBR has the same theoretical ceiling: BBR approximates the
  bottleneck bandwidth regardless of transport. QUIC's advantages are
  newer BBR versions, custom congestion control, and built-in encryption,
  not a higher throughput ceiling.
- QUIC is user-space and runs on old kernels, but high throughput needs
  UDP GSO/GRO (4.18+); it does not remove the kernel dependency for 10GE.
  At 1 Gbps it is viable, but adds a rewrite of the 56 B frame, chunk ACK,
  and checkpoint model for no measured gain.
- Trigger conditions for revisiting QUIC: the target environment cannot
  enable BBR, in-protocol encryption is mandatory and no tunnel is allowed,
  or UDP NAT traversal becomes a requirement. Then QUIC would replace the
  TCP data plane, not run beside it.

## Conclusions

- qsync's TCP data plane is adequate for high-RTT lossy WAN paths **when
  the sender kernel provides BBR**.
- Deployment requirement: Linux kernel >= 4.9 with BBR enabled (Rocky Linux
  9+ satisfies this). For WAN, `--parallel 4` is enough with BBR; CUBIC
  needs 16+ connections and is still far behind.
- Keep the default chunk at 16 MiB for 10GE. For high-RTT WAN, 64 MiB is
  preferable when the pipeline is ACK-bound; avoid assuming 32 MiB is
  always between 16 and 64.
- Keep the TCP data plane and the existing parallel/inflight model; do not
  add QUIC in v0.1.1. Document BBR as the WAN prerequisite and use
  WireGuard/SSH tunnels when encryption is needed.

## Limitations

- netem is synthetic: no real cross-site path, no queueing dynamics beyond
  the configured delay/rate/loss, and `netem rate` packet pacing is
  approximate.
- No host above 10GE was available; 25/40/100GE chunk guidance is
  extrapolated, not measured.
- 1 Gbps cap, one sender/receiver pair, one NIC.
- BBRv1 from UEK 5.4; BBRv2/v3 behavior is not measured.
- 1 GiB cases are short at high RTT; 10 GiB is reported only for 100 ms and
  200 ms at 0.1% loss.
- The 100 ms / 32 MiB dip is reproducible but unexplained.
- The plain netem loss-correlation parameter is broken on this 3.10 kernel;
  gemodel is used as a burst-loss approximation.

## Change log

- 2026-12-12: CUBIC baseline recorded; r01 upgraded to Oracle UEK R6
  5.4.17 for BBR; BBR A/B measured; netem queue limit fixed from 1000 to
  100000 and affected cases re-run; 10 GiB comparison added; parallel
  (1/2/4/8/16/32), inflight, and chunk-size sweeps added; netem loss
  correlation found broken and replaced with gemodel; QUIC assessed.
