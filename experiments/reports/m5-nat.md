# Experiment: M5 NAT and firewall validation

- **Status**: complete
- **Date (UTC)**: 2026-12-11
- **Commit**: `a8670eb` plus the uncommitted M5 NAT harness; image
  `qsync-m5:dev`
  (`sha256:ebb3f58ed9638f9aeeb526743c5bbafaf01fd2e037787808bc9189eb56f9ce49`)
- **Config**: `experiments/configs/m5-nat.json`
- **Runner**: `experiments/scripts/run_m5_nat.py`
- **Raw results**:
  - `experiments/results/m5-nat-20261211T142359Z/`
  - `experiments/results/m5-nat-20261211T142433Z/`
  - `experiments/results/m5-nat-20261211T142455Z/`
- **Host**: macOS 14.2.1, Docker Desktop 29.9.3, qsync release build from
  `rust:1.100.1`
- **Network**: three containers and two user-defined bridges:
  client `172.30.0.2`, router `172.30.0.254` / `172.31.0.254`, server
  `172.31.0.2`. The router performs DNAT and MASQUERADE; its `FORWARD` policy
  is `DROP` with an explicit allowlist.
- **Source**: 1 GiB `/dev/urandom` file generated per run; destination is a
  3 GiB tmpfs.
- **Runs**: 3 positive runs; each run also performs one negative run.

## Hypothesis

- With DNAT for SSH `2222 -> 22` and data ports `40000-40010`, plus
  MASQUERADE and a `FORWARD` allowlist for those ports, `qsync send` should
  complete and produce a matching SHA-256.
- If the firewall is effective, a qsync run using `40100-40110` should fail
  even though the router DNATs that range: the `FORWARD` chain only allows
  `40000-40010`.
- `--port-range` is the deployment contract for firewall/NAT setups; the
  server must bind inside the requested range and report that port in `ready`.

## Variables

- Independent: none within a positive run; the negative run changes only the
  qsync data port range.
- Fixed: 1 GiB source, 4 MiB chunks, 4 parallel connections, 3 GiB tmpfs,
  SSH port 2222, data range `40000-40010`, DNAT range `40000-40110`.
- Measurement: qsync sender MiB/s, reported `ready` port, SHA-256 equality,
  residual sidecar files, negative-run exit code and error class.

## Commands

```bash
docker build --target m5-runtime -t qsync-m5:dev .

python3 -I experiments/scripts/run_m5_nat.py \
  experiments/configs/m5-nat.json --skip-build
```

(Repeated twice for three total positive runs.)

The router rules recorded by the runner are:

```text
-P FORWARD DROP
-A FORWARD -m conntrack --ctstate RELATED,ESTABLISHED -j ACCEPT
-A FORWARD -s 172.30.0.0/24 -d 172.31.0.2/32 -p tcp --dport 22 -j ACCEPT
-A FORWARD -s 172.30.0.0/24 -d 172.31.0.2/32 -p tcp --dport 40000:40010 -j ACCEPT

-A PREROUTING -d 172.30.0.254/32 -p tcp --dport 2222 -j DNAT --to-destination 172.31.0.2:22
-A PREROUTING -d 172.30.0.254/32 -p tcp --dport 40000:40110 -j DNAT --to-destination 172.31.0.2
-A POSTROUTING -s 172.30.0.0/24 -d 172.31.0.0/24 -j MASQUERADE
```

## Results

| run | MiB/s | ready port | SHA-256 match | negative exit | negative elapsed |
|---|---:|---:|---|---:|---:|
| `142359Z` | 2123.9 | 40000 | yes | 4 | 10.309 s |
| `142433Z` | 2218.0 | 40000 | yes | 4 | 10.327 s |
| `142455Z` | 2047.7 | 40000 | yes | 4 | 10.305 s |

Median positive throughput is 2123.9 MiB/s (min 2047.7, max 2218.0). This is
a tmpfs correctness run, not a NIC performance measurement.

## Observations

- All three positive runs sent 1,073,741,824 bytes in 256 chunks, reported
  `ready port=40000`, and left no `.qsync.part` or `.qsync.meta`.
- The negative run's server also bound `40100` and logged
  `sent ready port=40100`; the client failed with
  `connect 172.30.0.254:40100: connection timed out` and exited 4 after about
  10.3 s. The timeout, rather than a refusal, confirms the DNAT rule matched
  and the `FORWARD` chain dropped the packets.
- SSH, the JSON control channel, and all four TCP data connections traversed
  DNAT and MASQUERADE. The data plane did not require a separate address or
  port mapping beyond `--port-range`.
- The router's NAT table also contains Docker-generated `DOCKER_OUTPUT` and
  `DOCKER_POSTROUTING` chains; the qsync rules above are independent of them.

## Decision

- No qsync production change. The existing `--port-range` behavior is
  sufficient for server-behind-NAT deployments where the firewall forwards
  the same range and the SSH host is the data-path host.
- Mark the NAT/firewall item complete for M5. v0.1 still does not implement
  NAT traversal, `--data-host`, or hole punching; a deployment must configure
  DNAT/port forwarding.
- Keep the three-container harness in `experiments/`; it is not part of the
  release build.

## Limitations

- Linux container NAT and firewall, not physical routers, hardware firewalls
  or cloud security groups.
- One source size and one parallel setting; the run validates connectivity and
  the allowlist, not throughput scaling through NAT.
- The negative case uses the same router but a different data range; it does
  not test packet loss, conntrack exhaustion, or asymmetric routing.
- Root key-only SSH is test-only inside the isolated containers.

## Raw-data integrity

- `meta.json`, `raw.jsonl`, `runs.csv`, `summary.json`, `iptables.txt`,
  `positive.log`, `negative.log` present: yes (all three directories)
- All positive runs `status=ok`: yes
- All positive runs verified SHA-256 equality before recording `status=ok`:
  yes (3/3; the runner aborts on mismatch)
- All positive runs have a `ready_port` inside `40000-40010`: yes
- All positive runs have no residual `.qsync.part`/`.qsync.meta`: yes
- All negative runs were blocked and exited 4: yes (3/3)
