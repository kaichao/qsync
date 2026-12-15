#!/usr/bin/env python3
"""M9 W1-1: receiver UDP buffer sweep and receive adapter A/B at 10G WAN.

The local mode only uploads the runner/config and starts a detached queue on
the control host. The remote mode runs every case there and writes raw
results under the remote out directory; poll it with --status and fetch it
with --fetch when finished. Buffer/profile cases use an unchanged product
binary; adapter cases require an experimental binary and are disabled until
that binary is built and uploaded. No product default is changed.
"""

from __future__ import annotations

import argparse
import base64
import csv
import io
import json
import os
import re
import shlex
import subprocess
import sys
import tarfile
import time
import traceback
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CONFIG = ROOT / "experiments" / "configs" / "m9-w1-1.json"
REMOTE_DIR = "/root/m9/w1-1"
REMOTE_OUT = "/root/m9/w1-1/out"

SUMMARY_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
WRAP_RE = re.compile(r"W11_RC=(\d+)\s+W11_WALL_NS=(\d+)")
ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
PERF_STAT_RE = re.compile(r"^\s*([\d,]+)\s+(syscalls:sys_enter_\w+)")

FIELDS = [
    "case",
    "group",
    "binary",
    "run",
    "profile",
    "sender",
    "receiver",
    "direction",
    "protocol",
    "quic_connections",
    "parallel",
    "chunk_mib",
    "inflight",
    "quic_udp_buffer_mib",
    "size_mib",
    "delay_ms",
    "loss_pct",
    "rate",
    "tcp_cc",
    "rc",
    "wall_s",
    "mib_s",
    "size_ok",
    "sha_ok",
    "sender_cpu_user_s",
    "sender_cpu_sys_s",
    "sender_cpu_pct",
    "sender_peak_rss_kib",
    "sender_thread_pcpu_max",
    "sender_quic_thread_pcpu_max",
    "sender_procs_max",
    "sender_threads_max",
    "recv_cpu_user_s",
    "recv_cpu_sys_s",
    "recv_cpu_pct",
    "recv_peak_rss_kib",
    "recv_thread_pcpu_max",
    "recv_quic_thread_pcpu_max",
    "recv_procs_max",
    "recv_threads_max",
    "sender_udp_in_datagrams",
    "sender_udp_out_datagrams",
    "sender_udp_in_errors",
    "sender_udp_rcvbuf_errors",
    "sender_udp_sndbuf_errors",
    "recv_udp_in_datagrams",
    "recv_udp_out_datagrams",
    "recv_udp_in_errors",
    "recv_udp_rcvbuf_errors",
    "recv_udp_sndbuf_errors",
    "sender_rx_packets",
    "sender_tx_packets",
    "sender_rx_bytes",
    "sender_tx_bytes",
    "sender_rx_drop",
    "sender_tx_drop",
    "recv_rx_packets",
    "recv_tx_packets",
    "recv_rx_bytes",
    "recv_tx_bytes",
    "recv_rx_drop",
    "recv_tx_drop",
    "sender_sys_sendmsg",
    "sender_sys_recvmsg",
    "sender_sys_sendmmsg",
    "sender_sys_recvmmsg",
    "sender_sys_futex",
    "recv_sys_sendmsg",
    "recv_sys_recvmsg",
    "recv_sys_sendmmsg",
    "recv_sys_recvmmsg",
    "recv_sys_futex",
    "sender_perf_report",
    "recv_perf_report",
    "sender_perf_comm_report",
    "recv_perf_comm_report",
    "sender_perf_swapper_report",
    "recv_perf_swapper_report",
    "sender_perf_stat_file",
    "recv_perf_stat_file",
    "note",
]

SSH_OPTS = [
    "-o",
    "BatchMode=yes",
    "-o",
    "ConnectTimeout=8",
    "-o",
    "ServerAliveInterval=10",
    "-o",
    "ServerAliveCountMax=3",
]

SAMPLER_SCRIPT = r'''#!/bin/bash
proc_name="$1"
iface="$2"
out="$3"
stop="$4"
start_file="${out}.start"
rm -f "$stop" "$out" "$start_file"

read_snmp_udp() {
  local suffix="$1"
  awk -v s="$suffix" '/^Udp:/ {if (++n == 2) {
    print "udp_in_datagrams" s "=" $2;
    print "udp_no_ports" s "=" $3;
    print "udp_in_errors" s "=" $4;
    print "udp_out_datagrams" s "=" $5;
    print "udp_rcvbuf_errors" s "=" $6;
    print "udp_sndbuf_errors" s "=" $7;
    print "udp_in_csum_errors" s "=" $8;
    print "udp_ignored_multi" s "=" $9
  }}' /proc/net/snmp
}

read_netdev() {
  local suffix="$1"
  awk -v dev="$iface" '{line=$0; sub(/^[ \t]+/, "", line);
    if (index(line, dev ":") == 1) {sub(/^[^:]*:/, "", line); print line}}' /proc/net/dev |
  awk -v s="$suffix" '{
    print "iface_rx_bytes" s "=" $1;
    print "iface_rx_packets" s "=" $2;
    print "iface_rx_errs" s "=" $3;
    print "iface_rx_drop" s "=" $4;
    print "iface_tx_bytes" s "=" $9;
    print "iface_tx_packets" s "=" $10;
    print "iface_tx_errs" s "=" $11;
    print "iface_tx_drop" s "=" $12
  }'
}

{
  read_snmp_udp _start
  read_netdev _start
} > "$start_file"

first_ns=0
last_ns=0
first_u=0
first_s=0
last_u=0
last_s=0
max_procs=0
max_threads=0
peak_rss=0
tmax=0
qmax=0
samples=0

while [ ! -f "$stop" ]; do
  now=$(date +%s%N)
  pids=$(pgrep -x "$proc_name" 2>/dev/null || true)
  cnt=0
  sum_u=0
  sum_s=0
  sum_threads=0
  for pid in $pids; do
    [ -r "/proc/$pid/stat" ] || continue
    rest=$(sed 's/.*) //' "/proc/$pid/stat" 2>/dev/null) || continue
    set -- $rest
    u=${12:-0}
    s=${13:-0}
    sum_u=$((sum_u + u))
    sum_s=$((sum_s + s))
    cnt=$((cnt + 1))
    th=$(ls "/proc/$pid/task" 2>/dev/null | wc -l)
    sum_threads=$((sum_threads + th))
    rss=$(awk '/^VmHWM:/ {print $2}' "/proc/$pid/status" 2>/dev/null)
    if [ -n "$rss" ] && [ "$rss" -gt "$peak_rss" ]; then
      peak_rss=$rss
    fi
    vals=$(ps -L -o pcpu=,comm= -p "$pid" 2>/dev/null |
      awk '$2 ~ /^qsync/ {if ($1 + 0 > m) m = $1 + 0}
           $2 ~ /^qsync-quic/ {if ($1 + 0 > q) q = $1 + 0}
           END {print m + 0, q + 0}')
    set -- $vals
    t=${1:-0}
    q=${2:-0}
    if awk -v a="$t" -v b="$tmax" 'BEGIN {exit !(a > b)}'; then tmax=$t; fi
    if awk -v a="$q" -v b="$qmax" 'BEGIN {exit !(a > b)}'; then qmax=$q; fi
  done
  if [ "$cnt" -gt 0 ]; then
    if [ "$first_ns" -eq 0 ]; then
      first_ns=$now
      first_u=$sum_u
      first_s=$sum_s
    fi
    last_ns=$now
    last_u=$sum_u
    last_s=$sum_s
    if [ "$cnt" -gt "$max_procs" ]; then max_procs=$cnt; fi
    if [ "$sum_threads" -gt "$max_threads" ]; then max_threads=$sum_threads; fi
    samples=$((samples + 1))
  fi
  sleep 0.2
done

{
  cat "$start_file"
  echo "first_ns=$first_ns"
  echo "last_ns=$last_ns"
  echo "hz=$(getconf CLK_TCK)"
  echo "first_u_ticks=$first_u"
  echo "first_s_ticks=$first_s"
  echo "last_u_ticks=$last_u"
  echo "last_s_ticks=$last_s"
  echo "max_procs=$max_procs"
  echo "max_threads=$max_threads"
  echo "peak_rss_kib=$peak_rss"
  echo "thread_pcpu_max=$tmax"
  echo "quic_thread_pcpu_max=$qmax"
  echo "samples=$samples"
  read_snmp_udp _end
  read_netdev _end
} > "$out"
'''

PROBE_C = r'''#include <errno.h>
#include <netinet/in.h>
#include <stdio.h>
#include <sys/socket.h>

#ifndef UDP_SEGMENT
#define UDP_SEGMENT 103
#endif
#ifndef UDP_GRO
#define UDP_GRO 104
#endif

int main(void) {
  int s = socket(AF_INET, SOCK_DGRAM, 0);
  int v = 1500;
  errno = 0;
  int r = setsockopt(s, IPPROTO_UDP, UDP_SEGMENT, &v, sizeof(v));
  printf("UDP_SEGMENT rc=%d errno=%d\n", r, errno);
  v = 1;
  errno = 0;
  r = setsockopt(s, IPPROTO_UDP, UDP_GRO, &v, sizeof(v));
  printf("UDP_GRO rc=%d errno=%d\n", r, errno);
  return 0;
}
'''

CFG = {}
CONTROL_HOST = ""
HOSTS = []
ORIG_CC = {}
ORIG_SYSCTL = {}
PERF_PATH = {}
ENV_INFO = {}
SOURCE_HASH = {}
PERF_REPORTS = {}
FUTEX_TRACE_OK = False


def now_iso():
    return datetime.now(timezone.utc).isoformat()


def run(command, timeout, check=False, input_data=None):
    try:
        result = subprocess.run(
            command,
            input=input_data,
            text=True,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            timeout=timeout,
        )
    except subprocess.TimeoutExpired as error:
        stdout = error.stdout or ""
        stderr = error.stderr or ""
        if isinstance(stdout, bytes):
            stdout = stdout.decode(errors="replace")
        if isinstance(stderr, bytes):
            stderr = stderr.decode(errors="replace")
        result = subprocess.CompletedProcess(command, 124, stdout, stderr)
    if check and result.returncode != 0:
        raise RuntimeError(
            f"command failed ({result.returncode}): {' '.join(command)}\n"
            f"{result.stderr[-2000:]}"
        )
    return result


def call_on(host, command, timeout=120.0, check=False):
    if host == CONTROL_HOST:
        return run(["bash", "-c", command], timeout, check)
    target = CFG["hosts"][host]["ssh"]
    wrapped = "bash -c " + shlex.quote(command)
    return run(["ssh", *SSH_OPTS, target, wrapped], timeout, check)


def local_ssh(target, command, timeout=120.0, input_data=None, check=False):
    return run(
        ["ssh", *SSH_OPTS, target, command],
        timeout,
        check,
        input_data=input_data,
    )


def other_host(host):
    for name in HOSTS:
        if name != host:
            return name
    raise RuntimeError("need two hosts")


def workdir():
    return CFG.get("workdir") or CFG["source_dir"]


def binary_path(case):
    return case.get("qsync_bin") or CFG["qsync_bin"]


def proc_name_for(case):
    if case.get("proc_name"):
        return case["proc_name"]
    return Path(binary_path(case)).name[:15]


def binary_label(case):
    return case.get("binary") or Path(binary_path(case)).name


def source_path(size_mib):
    return f"{CFG['source_dir']}/source-{size_mib}mib.bin"


def dest_path(case, receiver, protocol, run_index):
    return (
        f"{workdir()}/w11-{case['name']}-{protocol}-{run_index}.bin"
    )


def load_merged_config(path):
    raw = json.loads(Path(path).read_text())
    if raw.get("_merged"):
        return raw
    base_ref = raw.get("base_config", "m9-d3.json")
    base_path = Path(base_ref)
    if not base_path.is_absolute():
        base_path = Path(path).resolve().parent / base_path
    base = json.loads(base_path.read_text())
    cfg = dict(base)
    for key, value in raw.items():
        if key == "base_config":
            continue
        cfg[key] = value
    cfg["_merged"] = True
    if cfg.get("workdir"):
        for host in cfg.get("hosts", {}).values():
            host["workdir"] = cfg["workdir"]
    return cfg


def filter_cases(cases, args):
    prefixes = [p.strip() for p in args.cases.split(",") if p.strip()]
    protocols = [p.strip() for p in args.protocols.split(",") if p.strip()]
    selected = []
    for case in cases:
        if case.get("disabled"):
            continue
        if prefixes and not any(case["name"].startswith(p) for p in prefixes):
            continue
        item = dict(case)
        if protocols:
            item["protocols"] = [p for p in item["protocols"] if p in protocols]
            if not item["protocols"]:
                continue
        selected.append(item)
    return selected


def safe_tag(case, protocol, run_index):
    raw = f"{case['name']}-{protocol}-{run_index}"
    return re.sub(r"[^A-Za-z0-9_.-]", "_", raw)


def upload_text(host, path, content):
    payload = base64.b64encode(content.encode()).decode()
    parent = str(Path(path).parent)
    command = (
        f"mkdir -p {shlex.quote(parent)}; "
        f"printf '%s' {shlex.quote(payload)} | base64 -d > {shlex.quote(path)}; "
        f"chmod 755 {shlex.quote(path) if path.endswith('.sh') else shlex.quote(path)}"
    )
    call_on(host, command, timeout=60, check=True)


def ensure_source(host, size_mib):
    path = source_path(size_mib)
    seed = f"{CFG['source_dir']}/seed-64mib.bin"
    copies = size_mib // 64
    expected = size_mib * 1024 * 1024
    command = (
        f"mkdir -p {shlex.quote(CFG['source_dir'])} {shlex.quote(workdir())}; "
        f"if [ ! -f {shlex.quote(path)} ] || "
        f"[ \"$(stat -c %s {shlex.quote(path)} 2>/dev/null)\" != \"{expected}\" ]; then "
        f"[ -f {shlex.quote(seed)} ] || "
        f"dd if=/dev/urandom of={shlex.quote(seed)} bs=1M count=64 2>/dev/null; "
        f"rm -f {shlex.quote(path)}; "
        f"for i in $(seq 1 {copies}); do cat {shlex.quote(seed)}; done > {shlex.quote(path)}; "
        f"fi; stat -c %s {shlex.quote(path)}"
    )
    result = call_on(host, command, timeout=900, check=True)
    actual = int(result.stdout.strip().splitlines()[-1])
    if actual != expected:
        raise RuntimeError(f"{host}:{path} has {actual} bytes, expected {expected}")


def source_sha256(host, size_mib):
    key = (host, size_mib)
    if key not in SOURCE_HASH:
        path = source_path(size_mib)
        result = call_on(
            host, f"sha256sum {shlex.quote(path)} 2>/dev/null || true", timeout=300
        )
        fields = result.stdout.split()
        SOURCE_HASH[key] = fields[0] if fields else ""
    return SOURCE_HASH[key]


def sha256_on(host, path):
    result = call_on(host, f"sha256sum {shlex.quote(path)} 2>/dev/null || true", timeout=300)
    fields = result.stdout.split()
    return fields[0] if fields else ""


def detect_perf(host):
    result = call_on(host, "command -v perf 2>/dev/null || true", timeout=30)
    path = result.stdout.strip().splitlines()[-1] if result.stdout.strip() else ""
    if not path:
        for candidate in ("/root/m9/perf-w1", "/tmp/perf-w1"):
            probe = call_on(
                host, f"test -x {shlex.quote(candidate)} && echo ok || true", timeout=30
            )
            if probe.stdout.strip() == "ok":
                path = candidate
                break
    if not path:
        if host == CONTROL_HOST:
            real = call_on(
                CONTROL_HOST, "ls /usr/libexec/perf.* 2>/dev/null | head -1", timeout=30
            ).stdout.strip()
            if real:
                path = real
        else:
            real = call_on(
                CONTROL_HOST, "ls /usr/libexec/perf.* 2>/dev/null | head -1", timeout=30
            ).stdout.strip()
            target = CFG["hosts"][host]["ssh"]
            if real:
                run(
                    [
                        "scp",
                        "-q",
                        "-o",
                        "BatchMode=yes",
                        real,
                        f"{target}:/root/m9/perf-w1",
                    ],
                    timeout=120,
                    check=True,
                )
                path = "/root/m9/perf-w1"
    if not path:
        raise RuntimeError(f"no perf on {host}")
    ver = call_on(host, f"{shlex.quote(path)} --version", timeout=30, check=True)
    return path, ver.stdout.strip()


def probe_udp_offload(host):
    payload = base64.b64encode(PROBE_C.encode()).decode()
    command = (
        f"printf '%s' {shlex.quote(payload)} | base64 -d > /tmp/qsync_w11_probe.c; "
        "gcc -o /tmp/qsync_w11_probe /tmp/qsync_w11_probe.c && /tmp/qsync_w11_probe"
    )
    return call_on(host, command, timeout=60, check=True).stdout.strip()


def probe_futex_tracepoint(host, perf):
    command = (
        f"{shlex.quote(perf)} stat -a -e syscalls:sys_enter_futex -- sleep 0.1"
    )
    result = call_on(host, command, timeout=20)
    output = (result.stdout + "\n" + result.stderr).strip()
    return result.returncode == 0, output[-1000:]


def prepare(cases, out_dir):
    global CONTROL_HOST, HOSTS, ORIG_CC, ORIG_SYSCTL, PERF_PATH, ENV_INFO, FUTEX_TRACE_OK
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "logs").mkdir(exist_ok=True)
    (out_dir / "perf").mkdir(exist_ok=True)

    iface = CFG["iface"]
    baseline_bin = CFG["qsync_bin"]
    binaries = sorted({binary_path(case) for case in cases})
    binary_env = {host: {} for host in HOSTS}
    qsha = {}
    env = {}
    futex_ok = True

    for host in HOSTS:
        clear_netem(host)
        call_on(
            host,
            f"mkdir -p {shlex.quote(workdir())} {shlex.quote(CFG['source_dir'])}",
            timeout=60,
            check=True,
        )
        for path in binaries:
            version = call_on(
                host,
                f"test -x {shlex.quote(path)} && {shlex.quote(path)} --version",
                timeout=30,
                check=True,
            ).stdout.strip()
            sha = call_on(
                host, f"sha256sum {shlex.quote(path)}", timeout=60, check=True
            ).stdout.split()[0]
            binary_env[host][path] = {"sha256": sha, "version": version}

        orig = call_on(
            host,
            "sysctl -n net.core.rmem_max net.core.wmem_max 2>/dev/null || true",
            timeout=30,
        ).stdout.split()
        ORIG_SYSCTL[host] = orig
        rmem = int(CFG.get("rmem_max_bytes", 268435456))
        call_on(
            host,
            f"sysctl -w net.core.rmem_max={rmem} net.core.wmem_max={rmem} >/dev/null",
            timeout=30,
            check=True,
        )
        ORIG_CC[host] = call_on(
            host, "sysctl -n net.ipv4.tcp_congestion_control", timeout=30, check=True
        ).stdout.strip()

        perf_path, perf_ver = detect_perf(host)
        PERF_PATH[host] = perf_path
        futex_host_ok, futex_output = probe_futex_tracepoint(host, perf_path)
        futex_ok = futex_ok and futex_host_ok
        probe = probe_udp_offload(host)
        ethtool = call_on(
            host, f"ethtool -k {shlex.quote(iface)} 2>&1 || true", timeout=30
        ).stdout
        mtu = call_on(
            host, f"cat /sys/class/net/{shlex.quote(iface)}/mtu 2>/dev/null || true", timeout=30
        ).stdout.strip()
        nproc = call_on(host, "nproc 2>/dev/null || getconf _NPROCESSORS_ONLN", timeout=30).stdout.strip()
        kernel = call_on(host, "uname -r", timeout=30, check=True).stdout.strip()
        upload_text(host, "/tmp/qsync-w11-sampler.sh", SAMPLER_SCRIPT)
        baseline_sha = binary_env[host].get(baseline_bin, {}).get("sha256", "")
        qsha[host] = baseline_sha
        env[host] = {
            "kernel": kernel,
            "nproc": nproc,
            "mtu": mtu,
            "qsync_bin": baseline_bin,
            "qsync_sha256": baseline_sha,
            "binaries": binary_env[host],
            "perf_path": perf_path,
            "perf_version": perf_ver,
            "futex_tracepoint": {"ok": futex_host_ok, "output": futex_output},
            "udp_gso_gro_probe": probe,
            "ethtool": ethtool,
            "tcp_cc_initial": ORIG_CC[host],
            "sysctl_orig": ORIG_SYSCTL[host],
        }

    for path in binaries:
        shas = {binary_env[host][path]["sha256"] for host in HOSTS}
        if len(shas) != 1:
            raise RuntimeError(f"qsync binary hashes differ for {path}: {binary_env}")
    if len(set(qsha.values())) != 1 and baseline_bin in binaries:
        raise RuntimeError(f"qsync binary hashes differ: {qsha}")

    FUTEX_TRACE_OK = futex_ok
    if not futex_ok:
        syscalls = CFG.get("perf", {}).get("syscalls") or []
        CFG.setdefault("perf", {})["syscalls"] = [
            item for item in syscalls if "sys_enter_futex" not in item
        ]
        print("futex tracepoint unavailable; excluded from perf stat", flush=True)

    sizes_by_host = {}
    for case in cases:
        sizes_by_host.setdefault(case["sender"], set()).add(case["size_mib"])
    for host, sizes in sizes_by_host.items():
        for size_mib in sorted(sizes):
            ensure_source(host, size_mib)

    ENV_INFO = env
    (out_dir / "env.json").write_text(json.dumps(env, indent=2))
    print(
        "prepared env:",
        json.dumps(
            {
                h: {
                    "kernel": env[h]["kernel"],
                    "binaries": {
                        path: info["sha256"]
                        for path, info in env[h]["binaries"].items()
                    },
                    "futex_tracepoint": env[h]["futex_tracepoint"]["ok"],
                    "udp_probe": env[h]["udp_gso_gro_probe"],
                }
                for h in HOSTS
            },
            indent=2,
        ),
        flush=True,
    )
    return env


def clear_netem(host):
    try:
        call_on(host, f"tc qdisc del dev {shlex.quote(CFG['iface'])} root 2>/dev/null; true", timeout=30)
    except Exception:
        pass


def apply_netem(host, case):
    clear_netem(host)
    if not case.get("delay_ms") and not case.get("loss_pct") and not case.get("rate"):
        return
    loss = f"loss {case.get('loss_pct', 0):g}%"
    netem = f"netem delay {case['delay_ms']}ms {loss} limit 100000"
    if case.get("rate"):
        netem += f" rate {case['rate']}"
    port = CFG["data_port"]
    connections = max(int(case.get("quic_connections", 1)), 1)
    iface = CFG["iface"]
    commands = [
        f"tc qdisc add dev {shlex.quote(iface)} root handle 1: prio bands 3",
        f"tc qdisc add dev {shlex.quote(iface)} parent 1:3 handle 30: {netem}",
        f"tc filter add dev {shlex.quote(iface)} parent 1: protocol ip prio 1 "
        f"u32 match ip protocol 6 0xff match ip dport {port} 0xffff flowid 1:3",
    ]
    for offset in range(connections):
        commands.append(
            f"tc filter add dev {shlex.quote(iface)} parent 1: protocol ip prio 1 "
            f"u32 match ip protocol 17 0xff match ip dport {port + offset} 0xffff flowid 1:3"
        )
    for command in commands:
        call_on(host, command, timeout=30, check=True)


def set_tcp_cc(host, cc):
    available = call_on(
        host, "sysctl -n net.ipv4.tcp_available_congestion_control", timeout=30, check=True
    ).stdout
    if cc not in available.split():
        raise RuntimeError(f"{host} has no {cc}: {available.strip()}")
    call_on(host, f"sysctl -w net.ipv4.tcp_congestion_control={shlex.quote(cc)} >/dev/null", timeout=30, check=True)


def qsync_command(case, protocol, src, dst):
    sender = case["sender"]
    receiver = other_host(sender)
    target = f"{CFG['hosts'][receiver]['ssh']}:{dst}"
    port = CFG["data_port"]
    connections = max(int(case.get("quic_connections", 1)), 1)
    width = 1 if protocol == "tcp" else connections
    binary = binary_path(case)
    values = [
        binary,
        "send",
        src,
        target,
        "--remote-bin",
        binary,
        "--port-range",
        f"{port}-{port + width - 1}",
        "--parallel",
        str(case.get("parallel", CFG["tcp"]["parallel"])),
        "--inflight-chunks",
        str(case.get("inflight", CFG["tcp"]["inflight"])),
        "--chunk-size",
        f"{case.get('chunk_mib', CFG['tcp']['chunk_mib'])}MiB",
        "--protocol",
        protocol,
        "--overwrite",
    ]
    if protocol == "quic" or "quic_connections" in case or "quic_udp_buffer_mib" in case:
        values.extend(
            [
                "--quic-connections",
                str(connections),
                "--quic-udp-buffer",
                f"{int(case.get('quic_udp_buffer_mib', 64))}MiB",
            ]
        )
    return " ".join(shlex.quote(value) for value in values)


def start_sampler(host, tag, proc_name):
    out = f"/tmp/qsync-w11-{tag}.metrics"
    stop = f"/tmp/qsync-w11-{tag}.stop"
    log = f"/tmp/qsync-w11-{tag}.sampler.log"
    command = (
        f"rm -f {shlex.quote(stop)} {shlex.quote(out)} {shlex.quote(out + '.start')}; "
        "nohup bash /tmp/qsync-w11-sampler.sh "
        f"{shlex.quote(proc_name)} {shlex.quote(CFG['iface'])} "
        f"{shlex.quote(out)} {shlex.quote(stop)} > {shlex.quote(log)} 2>&1 < /dev/null & "
        "echo $!"
    )
    call_on(host, command, timeout=30, check=True)


def stop_sampler(host, tag, out_dir, role):
    out = f"/tmp/qsync-w11-{tag}.metrics"
    stop = f"/tmp/qsync-w11-{tag}.stop"
    command = f"touch {shlex.quote(stop)}; sleep 0.8; cat {shlex.quote(out)} 2>/dev/null || true"
    text = call_on(host, command, timeout=30).stdout
    path = out_dir / "logs" / f"{tag}-{role}.metrics"
    path.write_text(text)
    values = {}
    for line in text.splitlines():
        key, sep, value = line.partition("=")
        if sep:
            values[key.strip()] = value.strip()
    return values


def parse_cpu_metrics(values, prefix):
    result = {}
    try:
        first_ns = int(values.get("first_ns", "0"))
        last_ns = int(values.get("last_ns", "0"))
        hz = int(values.get("hz", "0"))
        first_u = int(values.get("first_u_ticks", "0"))
        first_s = int(values.get("first_s_ticks", "0"))
        last_u = int(values.get("last_u_ticks", "0"))
        last_s = int(values.get("last_s_ticks", "0"))
    except ValueError:
        return result
    if last_ns > first_ns and hz > 0 and last_u >= first_u and last_s >= first_s:
        elapsed = (last_ns - first_ns) / 1e9
        user_s = (last_u - first_u) / hz
        sys_s = (last_s - first_s) / hz
        result[prefix + "cpu_user_s"] = round(user_s, 3)
        result[prefix + "cpu_sys_s"] = round(sys_s, 3)
        result[prefix + "cpu_pct"] = round((user_s + sys_s) / elapsed * 100.0, 1) if elapsed > 0 else ""
    for src_key, dst_key in (
        ("peak_rss_kib", "peak_rss_kib"),
        ("thread_pcpu_max", "thread_pcpu_max"),
        ("quic_thread_pcpu_max", "quic_thread_pcpu_max"),
        ("max_procs", "procs_max"),
        ("max_threads", "threads_max"),
    ):
        if src_key in values:
            result[prefix + dst_key] = values[src_key]
    for field in (
        "udp_in_datagrams",
        "udp_out_datagrams",
        "udp_in_errors",
        "udp_rcvbuf_errors",
        "udp_sndbuf_errors",
    ):
        start = values.get(field + "_start")
        end = values.get(field + "_end")
        try:
            if start is not None and end is not None:
                diff = int(end) - int(start)
                if diff >= 0:
                    result[prefix + field] = diff
        except ValueError:
            pass
    for field in (
        "iface_rx_packets",
        "iface_tx_packets",
        "iface_rx_bytes",
        "iface_tx_bytes",
        "iface_rx_drop",
        "iface_tx_drop",
    ):
        field = field[6:]
        start = values.get(f"iface_{field}_start")
        end = values.get(f"iface_{field}_end")
        try:
            if start is not None and end is not None:
                diff = int(end) - int(start)
                if diff >= 0:
                    result[prefix + field] = diff
        except ValueError:
            pass
    return result


def parse_comm_report(text):
    comms = []
    for line in text.splitlines():
        match = re.match(r"^\s*[0-9.]+%\s+(\d+)\s+(.+?)\s*$", line)
        if not match:
            continue
        comm = match.group(2).strip()
        if (comm.startswith("qsync") or comm.startswith("ksoftirqd/")) and comm not in comms:
            comms.append(comm)
    return comms


def fallback_comms(proc_name):
    comms = [proc_name, "qsync-quic"]
    nproc = 24
    for env in ENV_INFO.values():
        try:
            nproc = max(nproc, int(env.get("nproc", "0")))
        except ValueError:
            pass
    for cpu in range(nproc):
        comms.append(f"ksoftirqd/{cpu}")
    return ",".join(comms)


def start_perf(host, tag, out_dir):
    perf = PERF_PATH.get(host)
    if not perf:
        return {}
    hz = CFG.get("perf", {}).get("sample_hz", 49)
    event = CFG.get("perf", {}).get("event", "cpu-clock")
    syscalls = CFG.get("perf", {}).get("syscalls") or [
        "syscalls:sys_enter_sendmsg",
        "syscalls:sys_enter_recvmsg",
        "syscalls:sys_enter_sendmmsg",
        "syscalls:sys_enter_recvmmsg",
        "syscalls:sys_enter_futex",
    ]
    data = f"/tmp/qsync-w11-{tag}.perf.data"
    stat = f"/tmp/qsync-w11-{tag}.perf-stat.txt"
    rec_pid = f"/tmp/qsync-w11-{tag}.perf-rec.pid"
    stat_pid = f"/tmp/qsync-w11-{tag}.perf-stat.pid"
    rec_log = f"/tmp/qsync-w11-{tag}.perf-rec.log"
    stat_log = f"/tmp/qsync-w11-{tag}.perf-stat.log"
    syscall_arg = shlex.quote(",".join(syscalls))
    command = (
        f"rm -f {shlex.quote(data)} {shlex.quote(stat)} {shlex.quote(rec_pid)} "
        f"{shlex.quote(stat_pid)} {shlex.quote(rec_log)} {shlex.quote(stat_log)}; "
        f"nohup {shlex.quote(perf)} record -a -g -F {int(hz)} -e {shlex.quote(event)} "
        f"-o {shlex.quote(data)} > {shlex.quote(rec_log)} 2>&1 < /dev/null & "
        f"echo $! > {shlex.quote(rec_pid)}; "
        f"nohup {shlex.quote(perf)} stat -a -e {syscall_arg} -o {shlex.quote(stat)} "
        f"> {shlex.quote(stat_log)} 2>&1 < /dev/null & "
        f"echo $! > {shlex.quote(stat_pid)}"
    )
    call_on(host, command, timeout=30, check=True)
    return {
        "data": data,
        "stat": stat,
        "rec_pid": rec_pid,
        "stat_pid": stat_pid,
        "rec_log": rec_log,
        "stat_log": stat_log,
    }


def stop_perf(host, tag, paths, out_dir, role, proc_name):
    if not paths:
        return {}

    def interrupt(pid_file, log_file):
        command = (
            f"pid=$(cat {shlex.quote(pid_file)} 2>/dev/null); "
            "[ -n \"$pid\" ] && kill -INT \"$pid\" 2>/dev/null || true; "
            "i=0; while [ $i -lt 20 ] && kill -0 \"$pid\" 2>/dev/null; do sleep 0.1; i=$((i+1)); done; "
            "[ -n \"$pid\" ] && kill -0 \"$pid\" 2>/dev/null && kill -TERM \"$pid\" 2>/dev/null || true; "
            "sleep 0.2; "
            f"cat {shlex.quote(log_file)} 2>/dev/null || true"
        )
        return call_on(host, command, timeout=30)

    interrupt(paths["rec_pid"], paths["rec_log"])
    interrupt(paths["stat_pid"], paths["stat_log"])

    perf = PERF_PATH[host]
    active = f"/tmp/qsync-w11-{tag}.perf-report-active.txt"
    comm_report = f"/tmp/qsync-w11-{tag}.perf-report-comm.txt"
    swapper_report = f"/tmp/qsync-w11-{tag}.perf-report-swapper.txt"
    comm_cmd = (
        f"{shlex.quote(perf)} report -i {shlex.quote(paths['data'])} --stdio "
        f"--no-children -n --sort comm --percent-limit 0.01 -g none "
        f"> {shlex.quote(comm_report)} 2>&1"
    )
    call_on(host, comm_cmd, timeout=180)
    comm_text = call_on(
        host, f"cat {shlex.quote(comm_report)} 2>/dev/null || true", timeout=60
    ).stdout
    comms = parse_comm_report(comm_text)
    if not comms:
        comms_text = fallback_comms(proc_name)
    else:
        comms_text = ",".join(comms)
    active_cmd = (
        f"{shlex.quote(perf)} report -i {shlex.quote(paths['data'])} --stdio "
        f"--no-children -n -c {shlex.quote(comms_text)} --percent-limit 0.01 "
        f"--sort symbol,dso -g none > {shlex.quote(active)} 2>&1; "
        f"{shlex.quote(perf)} report -i {shlex.quote(paths['data'])} --stdio "
        f"--no-children -n -c swapper --percent-limit 0.01 "
        f"--sort symbol,dso -g none > {shlex.quote(swapper_report)} 2>&1"
    )
    call_on(host, active_cmd, timeout=180)
    active_text = call_on(
        host, f"cat {shlex.quote(active)} 2>/dev/null || true", timeout=60
    ).stdout
    swapper_text = call_on(
        host, f"cat {shlex.quote(swapper_report)} 2>/dev/null || true", timeout=60
    ).stdout
    stat_text = call_on(
        host, f"cat {shlex.quote(paths['stat'])} 2>/dev/null || true", timeout=60
    ).stdout

    active_file = out_dir / "perf" / f"{tag}-{role}-active.txt"
    comm_file = out_dir / "perf" / f"{tag}-{role}-comm.txt"
    swapper_file = out_dir / "perf" / f"{tag}-{role}-swapper.txt"
    stat_file = out_dir / "perf" / f"{tag}-{role}-stat.txt"
    active_file.write_text(active_text)
    comm_file.write_text(comm_text)
    swapper_file.write_text(swapper_text)
    stat_file.write_text(stat_text)

    counts = {}
    for line in stat_text.splitlines():
        match = PERF_STAT_RE.match(line)
        if match:
            counts[match.group(2)] = int(match.group(1).replace(",", ""))
    result = {
        "active_path": str(active_file.relative_to(out_dir)),
        "comm_path": str(comm_file.relative_to(out_dir)),
        "swapper_path": str(swapper_file.relative_to(out_dir)),
        "stat_path": str(stat_file.relative_to(out_dir)),
    }
    for name in ("sendmsg", "recvmsg", "sendmmsg", "recvmmsg", "futex"):
        if f"syscalls:sys_enter_{name}" in counts:
            result[f"sys_{name}"] = counts[f"syscalls:sys_enter_{name}"]
    return result


def base_row(case, run_index, protocol):
    sender = case["sender"]
    receiver = other_host(sender)
    direction = "fwd" if sender == HOSTS[0] else "rev"
    return {
        "case": case["name"],
        "group": case.get("group", ""),
        "binary": binary_label(case),
        "run": run_index,
        "profile": bool(case.get("profile")),
        "sender": sender,
        "receiver": receiver,
        "direction": direction,
        "protocol": protocol,
        "quic_connections": int(case.get("quic_connections", 1)),
        "parallel": int(case.get("parallel", CFG["tcp"]["parallel"])),
        "chunk_mib": int(case.get("chunk_mib", CFG["tcp"]["chunk_mib"])),
        "inflight": int(case.get("inflight", CFG["tcp"]["inflight"])),
        "quic_udp_buffer_mib": (
            int(case.get("quic_udp_buffer_mib", 64)) if protocol == "quic" else ""
        ),
        "size_mib": case["size_mib"],
        "delay_ms": case["delay_ms"],
        "loss_pct": case["loss_pct"],
        "rate": case.get("rate") or "unlimited",
        "tcp_cc": "",
        "rc": 1,
        "wall_s": "",
        "mib_s": "",
        "size_ok": False,
        "sha_ok": "",
        "note": case.get("note", ""),
    }


def finish_row(row, log_text, wrapper_text, case):
    text = ANSI_RE.sub("", log_text + "\n" + wrapper_text)
    wrap = WRAP_RE.search(text)
    if wrap:
        row["rc"] = int(wrap.group(1))
        row["wall_s"] = round(int(wrap.group(2)) / 1e9, 3)
    summary = SUMMARY_RE.search(text)
    if summary:
        row["mib_s"] = round(float(summary.group(3)), 2)
        if not row["wall_s"]:
            row["wall_s"] = round(float(summary.group(2)), 3)
    elif not wrap:
        row["rc"] = 1
    return row


def run_case(case, protocol, run_index, out_dir, args):
    sender = case["sender"]
    receiver = other_host(sender)
    size_mib = case["size_mib"]
    size_bytes = size_mib * 1024 * 1024
    src = source_path(size_mib)
    dst = dest_path(case, receiver, protocol, run_index)
    tag = safe_tag(case, protocol, run_index)
    row = base_row(case, run_index, protocol)
    proc_name = proc_name_for(case)

    call_on(
        receiver,
        f"rm -f {shlex.quote(dst)} {shlex.quote(dst + '.qsync.part')} "
        f"{shlex.quote(dst + '.qsync.meta')}",
        timeout=120,
        check=True,
    )
    for host in (sender, receiver):
        call_on(host, f"pkill -x {shlex.quote(proc_name)} 2>/dev/null; true", timeout=30)

    if protocol == "tcp":
        cc = case.get("tcp_cc") or ("bbr" if CFG["hosts"][sender].get("bbr") else "cubic")
        set_tcp_cc(sender, cc)
        row["tcp_cc"] = cc

    apply_netem(sender, case)
    sampler_started = []
    perf_started = {}
    qlog = f"/tmp/qsync-w11-{tag}.log"
    try:
        for host in (sender, receiver):
            start_sampler(host, tag, proc_name)
            sampler_started.append(host)
        if case.get("profile"):
            for host in (sender, receiver):
                perf_started[host] = start_perf(host, tag, out_dir)
            time.sleep(0.5)
        else:
            time.sleep(0.3)

        qcmd = qsync_command(case, protocol, src, dst)
        wrapped = (
            "TIMEFORMAT='real %3R user %3U sys %3S'; "
            f"start=$(date +%s%N); {{ time {qcmd}; }} > {shlex.quote(qlog)} 2>&1; "
            "rc=$?; end=$(date +%s%N); "
            "echo \"W11_RC=$rc W11_WALL_NS=$((end-start))\""
        )
        timeout = case.get("timeout_s", args.timeout)
        result = call_on(sender, wrapped, timeout=timeout)
        wrapper_text = result.stdout + "\n" + result.stderr
        if result.returncode == 124:
            call_on(sender, f"pkill -x {shlex.quote(proc_name)} 2>/dev/null; true", timeout=15)
            call_on(receiver, f"pkill -x {shlex.quote(proc_name)} 2>/dev/null; true", timeout=15)
            row["note"] = (row["note"] + " timeout").strip()

        for host in list(perf_started):
            role = "sender" if host == sender else "recv"
            perf_info = stop_perf(host, tag, perf_started[host], out_dir, role, proc_name)
            key_prefix = "sender" if host == sender else "recv"
            if perf_info.get("active_path"):
                row[f"{key_prefix}_perf_report"] = perf_info["active_path"]
            if perf_info.get("comm_path"):
                row[f"{key_prefix}_perf_comm_report"] = perf_info["comm_path"]
            if perf_info.get("swapper_path"):
                row[f"{key_prefix}_perf_swapper_report"] = perf_info["swapper_path"]
            if perf_info.get("stat_path"):
                row[f"{key_prefix}_perf_stat_file"] = perf_info["stat_path"]
            for name in ("sendmsg", "recvmsg", "sendmmsg", "recvmmsg", "futex"):
                if f"sys_{name}" in perf_info:
                    row[f"{key_prefix}_sys_{name}"] = perf_info[f"sys_{name}"]
            del perf_started[host]

        for host in list(sampler_started):
            role = "sender" if host == sender else "recv"
            values = stop_sampler(host, tag, out_dir, role)
            prefix = "sender_" if host == sender else "recv_"
            row.update(parse_cpu_metrics(values, prefix))
            sampler_started.remove(host)

        log_text = call_on(
            sender, f"cat {shlex.quote(qlog)} 2>/dev/null || true", timeout=60
        ).stdout
        (out_dir / "logs" / f"{tag}.log").write_text(log_text)
        finish_row(row, log_text, wrapper_text, case)

        stat = call_on(
            receiver,
            f"stat -c %s {shlex.quote(dst)} 2>/dev/null || echo 0",
            timeout=60,
        ).stdout.strip()
        row["size_ok"] = stat.isdigit() and int(stat) == size_bytes
        if case.get("verify") and run_index == 1 and row["size_ok"]:
            source_hash = source_sha256(sender, size_mib)
            dest_hash = sha256_on(receiver, dst)
            row["sha_ok"] = bool(source_hash) and source_hash == dest_hash
            if not row["sha_ok"]:
                row["note"] = (row["note"] + " sha256 mismatch").strip()
    finally:
        clear_netem(sender)
        for host in sampler_started:
            role = "sender" if host == sender else "recv"
            try:
                stop_sampler(host, tag, out_dir, role)
            except Exception:
                pass
        for host in list(perf_started):
            try:
                role = "sender" if host == sender else "recv"
                stop_perf(host, tag, perf_started[host], out_dir, role, proc_name)
            except Exception:
                pass
        if not args.keep_outputs:
            try:
                call_on(
                    receiver,
                    f"rm -f {shlex.quote(dst)} {shlex.quote(dst + '.qsync.part')} "
                    f"{shlex.quote(dst + '.qsync.meta')}",
                    timeout=120,
                )
            except Exception:
                pass
    return row


def write_csv(rows, path):
    with path.open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=FIELDS, extrasaction="ignore")
        writer.writeheader()
        writer.writerows(rows)


def update_status(out_dir, state, **extra):
    payload = {
        "state": state,
        "updated_at": now_iso(),
        "pid": os.getpid(),
    }
    payload.update(extra)
    try:
        (out_dir / "status.json").write_text(json.dumps(payload, indent=2))
    except Exception:
        pass
    print("STATUS", json.dumps(payload, sort_keys=True), flush=True)


def restore_all():
    for host in HOSTS:
        clear_netem(host)
        if host in ORIG_CC and ORIG_CC[host]:
            try:
                call_on(
                    host,
                    f"sysctl -w net.ipv4.tcp_congestion_control={shlex.quote(ORIG_CC[host])} >/dev/null 2>&1; true",
                    timeout=30,
                )
            except Exception:
                pass
        if host in ORIG_SYSCTL and len(ORIG_SYSCTL[host]) >= 2:
            try:
                rmem, wmem = ORIG_SYSCTL[host][0], ORIG_SYSCTL[host][1]
                call_on(
                    host,
                    f"sysctl -w net.core.rmem_max={int(rmem)} net.core.wmem_max={int(wmem)} >/dev/null 2>&1; true",
                    timeout=30,
                )
            except Exception:
                pass


def remote_main(args):
    global CFG, CONTROL_HOST, HOSTS
    CFG = json.loads(Path(args.config).read_text())
    CONTROL_HOST = CFG.get("control_host") or list(CFG["hosts"].keys())[0]
    HOSTS = list(CFG["hosts"].keys())
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    cases = filter_cases(CFG["cases"], args)
    if not cases:
        print("no matching cases", file=sys.stderr)
        return 2
    measured = [c for c in cases if not c.get("warmup")]
    warmups = [c for c in cases if c.get("warmup")]
    total_runs = sum(len(c["protocols"]) * c["repeat"] for c in measured)
    write_csv([], out_dir / "results.csv")
    (out_dir / "results.jsonl").write_text("")
    started_at = now_iso()
    update_status(
        out_dir,
        "starting",
        started_at=started_at,
        output_dir=str(out_dir),
        control_host=CONTROL_HOST,
        total_runs=total_runs,
    )
    rows = []
    try:
        prepare(cases, out_dir)
        for case in warmups:
            for protocol in case["protocols"]:
                for run_index in range(1, case["repeat"] + 1):
                    update_status(
                        out_dir,
                        "warmup",
                        started_at=started_at,
                        current_case=case["name"],
                        current_protocol=protocol,
                        current_run=run_index,
                        completed_rows=0,
                        total_runs=total_runs,
                    )
                    row = run_case(case, protocol, run_index, out_dir, args)
                    print(
                        f"WARMUP {row['case']} {row['protocol']} run {row['run']}: "
                        f"{row['mib_s'] or '-'} MiB/s rc={row['rc']} size_ok={row['size_ok']}",
                        flush=True,
                    )
                    if row["rc"] != 0 or not row["size_ok"]:
                        raise RuntimeError(f"warm-up failed: {row}")
        for case in measured:
            for protocol in case["protocols"]:
                for run_index in range(1, case["repeat"] + 1):
                    update_status(
                        out_dir,
                        "running",
                        started_at=started_at,
                        current_case=case["name"],
                        current_protocol=protocol,
                        current_run=run_index,
                        completed_rows=len(rows),
                        total_runs=total_runs,
                    )
                    try:
                        row = run_case(case, protocol, run_index, out_dir, args)
                    except RuntimeError as error:
                        row = base_row(case, run_index, protocol)
                        row["note"] = (row["note"] + f" {error}").strip()
                    rows.append(row)
                    write_csv(rows, out_dir / "results.csv")
                    with (out_dir / "results.jsonl").open("a") as handle:
                        handle.write(json.dumps(row) + "\n")
                    print(
                        f"{row['case']} {row['protocol']} run {row['run']}: "
                        f"{row['mib_s'] or '-'} MiB/s rc={row['rc']} "
                        f"size_ok={row['size_ok']} sha_ok={row['sha_ok']}",
                        flush=True,
                    )
        update_status(
            out_dir,
            "finished",
            started_at=started_at,
            completed_rows=len(rows),
            total_runs=total_runs,
            finished_at=now_iso(),
        )
        return 0
    except Exception as error:
        update_status(
            out_dir,
            "failed",
            started_at=started_at,
            completed_rows=len(rows),
            total_runs=total_runs,
            error=str(error),
            traceback=traceback.format_exc(),
        )
        raise
    finally:
        restore_all()


def local_dry_run(args):
    cfg = load_merged_config(args.config)
    cases = filter_cases(cfg["cases"], args)
    for case in cases:
        for protocol in case["protocols"]:
            for run_index in range(1, case["repeat"] + 1):
                print(
                    f"{case['name']}: group={case.get('group', '')} "
                    f"binary={binary_label(case)} sender={case['sender']} "
                    f"size={case['size_mib']}mib delay={case['delay_ms']}ms "
                    f"loss={case['loss_pct']:g}% rate={case.get('rate')} "
                    f"protocol={protocol} N={case.get('quic_connections', 1)} "
                    f"parallel={case.get('parallel')} "
                    f"budget={case.get('quic_udp_buffer_mib', 64)}MiB "
                    f"profile={case.get('profile', False)} run={run_index}"
                )
    return 0


def local_launch(args):
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    script_text = Path(__file__).read_text()
    merged_text = json.dumps(cfg, indent=2)
    local_ssh(target, f"mkdir -p {shlex.quote(REMOTE_DIR)}", timeout=60, check=True)
    local_ssh(
        target,
        f"cat > {shlex.quote(REMOTE_DIR + '/run_m9_w1_1.py')}",
        timeout=60,
        input_data=script_text,
        check=True,
    )
    local_ssh(
        target,
        f"cat > {shlex.quote(REMOTE_DIR + '/config.json')}",
        timeout=60,
        input_data=merged_text,
        check=True,
    )
    filters = []
    if args.cases:
        filters.extend(["--cases", shlex.quote(args.cases)])
    if args.protocols:
        filters.extend(["--protocols", shlex.quote(args.protocols)])
    filter_text = " ".join(filters)
    launch = (
        f"cd {shlex.quote(REMOTE_DIR)} && rm -f run.pid run.log && "
        f"rm -rf {shlex.quote(REMOTE_OUT)} && mkdir -p {shlex.quote(REMOTE_OUT)}; "
        "(if command -v setsid >/dev/null 2>&1; then "
        f"nohup setsid /usr/bin/python run_m9_w1_1.py --remote-exec "
        f"--config config.json --out-dir {shlex.quote(REMOTE_OUT)} {filter_text} "
        f"> run.log 2>&1 < /dev/null & "
        "else "
        f"nohup /usr/bin/python run_m9_w1_1.py --remote-exec "
        f"--config config.json --out-dir {shlex.quote(REMOTE_OUT)} {filter_text} "
        f"> run.log 2>&1 < /dev/null & "
        "fi; echo $! > run.pid); cat run.pid"
    )
    result = local_ssh(target, launch, timeout=60, check=True)
    pid = result.stdout.strip().splitlines()[-1] if result.stdout.strip() else ""
    print(f"launched remote queue pid={pid} dir={REMOTE_DIR} out={REMOTE_OUT}")
    return 0


def local_status(args):
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    command = (
        f"if [ -f {shlex.quote(REMOTE_OUT + '/status.json')} ]; then "
        f"cat {shlex.quote(REMOTE_OUT + '/status.json')}; "
        f"else echo '{{\"state\":\"no-status\"}}'; fi; "
        f"echo '--- log tail ---'; tail -n {int(args.tail)} {shlex.quote(REMOTE_DIR + '/run.log')} 2>/dev/null || true"
    )
    result = local_ssh(target, command, timeout=60)
    print(result.stdout)
    return 0


def local_fetch(args):
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    command = f"tar -C {shlex.quote(REMOTE_OUT)} -czf - ."
    result = subprocess.run(
        ["ssh", *SSH_OPTS, target, command], stdout=subprocess.PIPE, stderr=subprocess.PIPE
    )
    if result.returncode != 0:
        raise RuntimeError(result.stderr.decode(errors="replace"))
    dest = Path(args.fetch).resolve()
    dest.mkdir(parents=True, exist_ok=True)
    with tarfile.open(fileobj=io.BytesIO(result.stdout), mode="r:gz") as archive:
        archive.extractall(dest)
    print(f"fetched {REMOTE_OUT} -> {dest}")
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG))
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--launch", action="store_true")
    parser.add_argument("--status", action="store_true")
    parser.add_argument("--tail", type=int, default=30)
    parser.add_argument("--fetch", default="")
    parser.add_argument("--remote-exec", action="store_true")
    parser.add_argument("--out-dir", default=REMOTE_OUT)
    parser.add_argument("--cases", default="")
    parser.add_argument("--protocols", default="")
    parser.add_argument("--timeout", type=float, default=2400.0)
    parser.add_argument("--keep-outputs", action="store_true")
    args = parser.parse_args()

    if args.remote_exec:
        return remote_main(args)
    if args.dry_run:
        return local_dry_run(args)
    if args.launch:
        return local_launch(args)
    if args.status:
        return local_status(args)
    if args.fetch:
        return local_fetch(args)
    parser.print_help()
    return 2


if __name__ == "__main__":
    sys.exit(main())
