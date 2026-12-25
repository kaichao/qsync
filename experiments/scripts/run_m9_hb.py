#!/usr/bin/env python3
"""M9 high-bandwidth plan: 10GE LAN and simulated WAN runner.

The local mode uploads the runner and merged config to the control host and
starts a detached queue there. The remote mode runs the iperf3 link baseline
or the qsync matrix and writes raw results under the remote output directory;
poll it with --status and fetch it with --fetch. No product code or default is
changed.

Typical use:
  python3 -I experiments/scripts/run_m9_hb.py --dry-run
  python3 -I experiments/scripts/run_m9_hb.py --launch --link-baseline
  python3 -I experiments/scripts/run_m9_hb.py --launch --cases HB10-SMOKE
  python3 -I experiments/scripts/run_m9_hb.py --launch --cases HB10-LAN
  python3 -I experiments/scripts/run_m9_hb.py --status
  python3 -I experiments/scripts/run_m9_hb.py --fetch experiments/results/...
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
import statistics
import subprocess
import sys
import tarfile
import time
import traceback
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CONFIG = ROOT / "experiments" / "configs" / "m9-hb-10ge.json"
REMOTE_DIR = "/root/m9/hb-10ge"
REMOTE_OUT = "/root/m9/hb-10ge/out"

SUMMARY_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
WRAP_RE = re.compile(r"HB_RC=(\d+)\s+HB_WALL_NS=(\d+)")
ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
SELECTED_RE = re.compile(
    r"data transport selected.*?protocol=(\w+).*?(?:server_transport|launch_transport)=(\S+)"
    r".*?auto_bbr=(true|false).*?transport=(\w+)"
)
AUTO_RE = re.compile(
    r"auto selected data transport.*?rtt_ms=([\d.]+)"
    r".*?handshake_lost_packets=(\d+).*?transport=(\w+)"
)

FIELDS = [
    "case",
    "run",
    "phase",
    "sender",
    "receiver",
    "direction",
    "protocol",
    "selected",
    "server_transport",
    "auto_bbr",
    "rtt_ms",
    "handshake_lost_packets",
    "quic_connections",
    "parallel",
    "tcp_socket_buffer_mib",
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
    "sender_irq_events",
    "recv_irq_events",
    "sender_nic_rx_errors",
    "sender_nic_rx_drops",
    "sender_nic_rx_discards",
    "sender_nic_rx_buf_errors",
    "sender_nic_tx_errors",
    "sender_nic_tx_discards",
    "sender_nic_tx_drops",
    "sender_nic_missed_irqs",
    "sender_nic_rx_l4_csum_errors",
    "recv_nic_rx_errors",
    "recv_nic_rx_drops",
    "recv_nic_rx_discards",
    "recv_nic_rx_buf_errors",
    "recv_nic_tx_errors",
    "recv_nic_tx_discards",
    "recv_nic_tx_drops",
    "recv_nic_missed_irqs",
    "recv_nic_rx_l4_csum_errors",
    "sender_slave_netdev",
    "recv_slave_netdev",
    "note",
]

LINK_FIELDS = [
    "direction",
    "sender",
    "receiver",
    "parallel",
    "seconds",
    "omit",
    "rc",
    "mib_s_sent",
    "mib_s_received",
    "retransmits",
    "bytes",
    "sender_slave_netdev",
    "receiver_slave_netdev",
    "error",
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

read_netdev_one() {
  local dev="$1" suffix="$2" prefix="$3"
  awk -v dev="$dev" '{line=$0; sub(/^[ \t]+/, "", line);
    if (index(line, dev ":") == 1) {sub(/^[^:]*:/, "", line); print line}}' /proc/net/dev |
  awk -v s="$suffix" -v p="$prefix" '{
    print p "rx_bytes" s "=" $1;
    print p "rx_packets" s "=" $2;
    print p "rx_errs" s "=" $3;
    print p "rx_drop" s "=" $4;
    print p "tx_bytes" s "=" $9;
    print p "tx_packets" s "=" $10;
    print p "tx_errs" s "=" $11;
    print p "tx_drop" s "=" $12
  }'
}

read_netdev() {
  local suffix="$1"
  read_netdev_one "$iface" "$suffix" "iface_"
  if [ -r "/sys/class/net/$iface/bonding/slaves" ]; then
    for dev in $(cat "/sys/class/net/$iface/bonding/slaves"); do
      read_netdev_one "$dev" "$suffix" "slave_${dev}_"
    done
  fi
}

read_irq() {
  local devs="$iface"
  if [ -r "/sys/class/net/$iface/bonding/slaves" ]; then
    devs=$(cat "/sys/class/net/$iface/bonding/slaves")
  fi
  for dev in $devs; do
    pci=$(basename "$(readlink -f "/sys/class/net/$dev/device" 2>/dev/null)")
    if [ -n "$pci" ] && [ "$pci" != "." ]; then
      grep -F "pci:$pci" /proc/interrupts 2>/dev/null
    else
      grep -i "$dev" /proc/interrupts 2>/dev/null
    fi
  done |
    awk '{s=0; for (i=2; i<=NF; i++) {
      if ($i ~ /^[0-9]+$/) s+=$i; else break
    } print s}' |
    awk '{t+=$1} END {print t+0}'
}

read_nic_stats() {
  local suffix="$1"
  local devs="$iface"
  if [ -r "/sys/class/net/$iface/bonding/slaves" ]; then
    devs=$(cat "/sys/class/net/$iface/bonding/slaves")
  fi
  for dev in $devs; do
    ethtool -S "$dev" 2>/dev/null
  done | awk -v s="$suffix" -F': ' '
    { n=$2; sub(/^[ \t]+/, "", n); sub(/[ \t]+$/, "", n);
      v=$3; sub(/[ \t]+$/, "", v);
      if (n ~ /^(rx_discards|rx_errors|rx_drops|rx_buf_errors|missed_irqs|tx_errors|tx_discards|tx_drops|rx_l4_csum_errors|rx_ucast_bytes|tx_ucast_bytes)$/ && v ~ /^[0-9]+$/) {
        sum[n] += v
      }
    }
    END { for (k in sum) printf "%s%s=%d\n", k, s, sum[k] }'
}

{
  read_snmp_udp _start
  read_netdev _start
  read_nic_stats _start
  echo "irq_events_start=$(read_irq)"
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
  echo "irq_events_end=$(read_irq)"
  read_snmp_udp _end
  read_netdev _end
  read_nic_stats _end
} > "$out"
'''

CFG = {}
CONTROL_HOST = ""
HOSTS = []
ORIG_CC = {}
ORIG_SYSCTL = {}
ORIG_BOND = {}
SOURCE_HASH = {}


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


def source_path(size_mib):
    return f"{CFG['source_dir']}/source-{size_mib}mib.bin"


def dest_path(case, receiver, protocol, phase, run_index):
    return (
        f"{workdir()}/hb-{case['name']}-{protocol}-{phase}-{run_index}.bin"
    )


def load_merged_config(path):
    raw = json.loads(Path(path).read_text())
    if raw.get("_merged"):
        return raw
    cfg = {}
    if "base_config" in raw:
        base_ref = raw["base_config"]
        base_path = Path(base_ref)
        if not base_path.is_absolute():
            base_path = Path(path).resolve().parent / base_path
        cfg = dict(load_merged_config(base_path))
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
        if prefixes and not any(case["name"].startswith(p) for p in prefixes):
            continue
        item = dict(case)
        if protocols:
            item["protocols"] = [p for p in item["protocols"] if p in protocols]
            if not item["protocols"]:
                continue
        selected.append(item)
    return selected


def build_schedule(cases):
    warmups = []
    for case in cases:
        for warm_index in range(1, int(case.get("warmup", 0)) + 1):
            for protocol in case["protocols"]:
                warmups.append((case, protocol, warm_index, "warmup"))
    measured = []
    max_repeat = max(int(case["repeat"]) for case in cases)
    for run_index in range(1, max_repeat + 1):
        for ci, case in enumerate(cases):
            if run_index > int(case["repeat"]):
                continue
            protos = list(case["protocols"])
            if protos:
                shift = (run_index - 1 + ci) % len(protos)
                protos = protos[shift:] + protos[:shift]
            for protocol in protos:
                measured.append((case, protocol, run_index, "measured"))
    return warmups, measured


def safe_tag(case, protocol, phase, run_index):
    raw = f"{case['name']}-{protocol}-{phase}-{run_index}"
    return re.sub(r"[^A-Za-z0-9_.-]", "_", raw)


def persistent_mode():
    return CFG.get("server_mode", "oneshot") == "persistent"


def cpu_prefix(cpus):
    if not cpus:
        return ""
    return f"taskset -c {shlex.quote(str(cpus))} "


def persistent_transport(case, protocol):
    if CFG.get("persistent_transport_mode") == "both":
        return "both"
    if protocol in ("tcp", "quic"):
        return protocol
    if protocol == "auto":
        return "tcp" if CFG["hosts"][case["sender"]].get("bbr") else "both"
    raise RuntimeError(f"unsupported protocol {protocol!r} in persistent mode")


def control_socket_path(
    receiver, transport, connections=1, quic_udp_buffer_mib=64
):
    suffix = "" if connections == 1 else f"-n{connections}"
    if int(quic_udp_buffer_mib) != 64:
        suffix += f"-u{int(quic_udp_buffer_mib)}"
    return f"{workdir()}/control-{receiver}-{transport}{suffix}.sock"


def case_quic_connections(case):
    return max(int(case.get("quic_connections", 1)), 1)


def case_quic_udp_buffer_mib(case):
    value = case.get("quic_udp_buffer_mib", CFG.get("quic_udp_buffer_mib", 64))
    return max(int(value), 1)


def build_persistent_groups(cases):
    order = []
    members = {}
    for case in cases:
        for protocol in case["protocols"]:
            receiver = other_host(case["sender"])
            transport = persistent_transport(case, protocol)
            connections = case_quic_connections(case) if transport in ("quic", "both") else 1
            udp_buffer = case_quic_udp_buffer_mib(case)
            key = (receiver, transport, connections, udp_buffer)
            if key not in members:
                members[key] = []
                order.append(key)
            item = dict(case)
            item["protocols"] = [protocol]
            members[key].append(item)
    groups = []
    for key in order:
        receiver, transport, connections, udp_buffer = key
        warmups, measured = build_schedule(members[key])
        groups.append(
            {
                "receiver": receiver,
                "transport": transport,
                "quic_connections": connections,
                "quic_udp_buffer_mib": udp_buffer,
                "warmups": warmups,
                "measured": measured,
            }
        )
    return groups


def start_persistent_server(
    receiver,
    transport,
    socket_path,
    quic_connections=1,
    quic_udp_buffer_mib=64,
):
    qbin = CFG["qsync_bin"]
    port = int(CFG["data_port"])
    connections = int(quic_connections) if transport in ("quic", "both") else 1
    udp_buffer = int(quic_udp_buffer_mib)
    parent = str(Path(socket_path).parent)
    call_on(
        receiver,
        f"mkdir -p {shlex.quote(parent)}; "
        f"{shlex.quote(qbin)} server --stop --control-socket "
        f"{shlex.quote(socket_path)} >/dev/null 2>&1; true",
        timeout=60,
    )
    tcp_buffer = CFG.get("tcp_socket_buffer_mib")
    tcp_buffer_arg = (
        f" --tcp-socket-buffer {int(tcp_buffer)}MiB" if tcp_buffer is not None else ""
    )
    command = (
        f"{cpu_prefix(CFG.get('receiver_cpu_affinity') or CFG.get('cpu_affinity'))}"
        f"{shlex.quote(qbin)} server --start "
        f"--control-socket {shlex.quote(socket_path)} "
        f"--transport {transport} --port-range {port}-{port + connections - 1} "
        f"--quic-connections {connections} --quic-udp-buffer {udp_buffer}MiB "
        "--checkpoint-bytes 16777216B --checkpoint-interval 100ms "
        f"--idle-timeout 60000ms{tcp_buffer_arg}"
    )
    result = call_on(receiver, command, timeout=60)
    if result.returncode != 0:
        raise RuntimeError(
            f"persistent server start failed ({result.returncode}): "
            f"{(result.stdout + result.stderr)[-1000:]}"
        )
    mode = call_on(
        receiver,
        f"stat -c %a {shlex.quote(socket_path)} 2>/dev/null || echo missing",
        timeout=30,
    ).stdout.strip()
    print(
        f"PERSISTENT server started receiver={receiver} transport={transport} "
        f"quic_connections={connections} quic_udp_buffer={udp_buffer}MiB "
        f"socket={socket_path} mode={mode}",
        flush=True,
    )


def stop_persistent_server(receiver, socket_path):
    qbin = CFG["qsync_bin"]
    result = call_on(
        receiver,
        f"{shlex.quote(qbin)} server --stop --control-socket "
        f"{shlex.quote(socket_path)}",
        timeout=120,
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"persistent server stop failed ({result.returncode}): "
            f"{(result.stdout + result.stderr)[-1000:]}"
        )
    exists = call_on(
        receiver,
        f"test -e {shlex.quote(socket_path)} && echo yes || echo no",
        timeout=30,
    ).stdout.strip()
    if exists == "yes":
        raise RuntimeError(f"persistent socket still exists: {socket_path}")
    print(
        f"PERSISTENT server stopped receiver={receiver} socket={socket_path}",
        flush=True,
    )


def upload_text(host, path, content):
    payload = base64.b64encode(content.encode()).decode()
    parent = str(Path(path).parent)
    command = (
        f"mkdir -p {shlex.quote(parent)}; "
        f"printf '%s' {shlex.quote(payload)} | base64 -d > {shlex.quote(path)}; "
        f"chmod 755 {shlex.quote(path)}"
    )
    call_on(host, command, timeout=60, check=True)


def ensure_source(host, size_mib):
    path = source_path(size_mib)
    expected = size_mib * 1024 * 1024
    command = (
        f"mkdir -p {shlex.quote(CFG['source_dir'])} {shlex.quote(workdir())}; "
        f"if [ ! -f {shlex.quote(path)} ] || "
        f"[ \"$(stat -c %s {shlex.quote(path)} 2>/dev/null)\" != \"{expected}\" ]; then "
        f"rm -f {shlex.quote(path)}; "
        f"dd if=/dev/urandom of={shlex.quote(path)} bs=1M count={size_mib} "
        "2>/dev/null; "
        f"fi; stat -c %s {shlex.quote(path)}"
    )
    result = call_on(host, command, timeout=1800, check=True)
    actual = int(result.stdout.strip().splitlines()[-1])
    if actual != expected:
        raise RuntimeError(f"{host}:{path} has {actual} bytes, expected {expected}")


def source_sha256(host, size_mib):
    key = (host, size_mib)
    if key not in SOURCE_HASH:
        SOURCE_HASH[key] = sha256_on(host, source_path(size_mib))
    return SOURCE_HASH[key]


def sha256_on(host, path):
    quoted = shlex.quote(path)
    command = (
        "if command -v openssl >/dev/null 2>&1; then "
        f"openssl dgst -sha256 {quoted} 2>/dev/null; "
        f"else sha256sum {quoted} 2>/dev/null; fi; true"
    )
    result = call_on(host, command, timeout=300)
    for token in result.stdout.split():
        if len(token) == 64 and all(c in "0123456789abcdefABCDEF" for c in token):
            return token.lower()
    return ""


def collect_env(host):
    iface = CFG["iface"]
    qbin = CFG["qsync_bin"]
    ethtool_k = call_on(
        host, f"ethtool -k {shlex.quote(iface)} 2>&1 || true", timeout=30
    ).stdout
    ethtool_l = call_on(
        host, f"ethtool -l {shlex.quote(iface)} 2>&1 || true", timeout=30
    ).stdout
    ethtool_g = call_on(
        host, f"ethtool -g {shlex.quote(iface)} 2>&1 || true", timeout=30
    ).stdout
    ethtool_x = call_on(
        host, f"ethtool -x {shlex.quote(iface)} 2>&1 || true", timeout=30
    ).stdout
    interrupts = call_on(
        host,
        f"grep -i {shlex.quote(iface)} /proc/interrupts 2>/dev/null || true",
        timeout=30,
    ).stdout
    bond_slaves = call_on(
        host,
        f"cat /sys/class/net/{shlex.quote(iface)}/bonding/slaves 2>/dev/null || true",
        timeout=30,
    ).stdout.split()
    bonding = call_on(
        host,
        f"cat /proc/net/bonding/{shlex.quote(iface)} 2>/dev/null || true",
        timeout=30,
    ).stdout
    bond_hash = call_on(
        host,
        f"awk '{{print $1}}' "
        f"/sys/class/net/{shlex.quote(iface)}/bonding/xmit_hash_policy "
        "2>/dev/null || true",
        timeout=30,
    ).stdout.strip()
    slave_ethtool = {}
    for slave in bond_slaves:
        slave_ethtool[slave] = call_on(
            host,
            f"ethtool -k {shlex.quote(slave)} 2>&1 || true",
            timeout=30,
        ).stdout
    return {
        "kernel": call_on(host, "uname -r", timeout=30, check=True).stdout.strip(),
        "nproc": call_on(
            host, "nproc 2>/dev/null || getconf _NPROCESSORS_ONLN", timeout=30
        ).stdout.strip(),
        "mtu": call_on(
            host,
            f"cat /sys/class/net/{shlex.quote(iface)}/mtu 2>/dev/null || true",
            timeout=30,
        ).stdout.strip(),
        "link_speed": call_on(
            host,
            f"cat /sys/class/net/{shlex.quote(iface)}/speed 2>/dev/null || true",
            timeout=30,
        ).stdout.strip(),
        "qsync_bin": qbin,
        "qsync_version": call_on(
            host, f"{shlex.quote(qbin)} --version", timeout=30, check=True
        ).stdout.strip(),
        "qsync_sha256": call_on(
            host, f"sha256sum {shlex.quote(qbin)}", timeout=60, check=True
        ).stdout.split()[0],
        "tcp_available_cc": call_on(
            host,
            "sysctl -n net.ipv4.tcp_available_congestion_control 2>/dev/null || true",
            timeout=30,
        ).stdout.strip(),
        "ethtool_k": ethtool_k,
        "ethtool_l": ethtool_l,
        "ethtool_g": ethtool_g,
        "ethtool_x": ethtool_x,
        "interrupts": interrupts,
        "bond_slaves": bond_slaves,
        "bonding": bonding,
        "bond_xmit_hash_policy": bond_hash,
        "slave_ethtool_k": slave_ethtool,
    }


def bond_hash_path():
    return (
        f"/sys/class/net/{shlex.quote(CFG['iface'])}/bonding/xmit_hash_policy"
    )


def tune_bond(host):
    wanted = CFG.get("bond_xmit_hash_policy")
    if not wanted:
        return None
    path = bond_hash_path()
    original = call_on(
        host,
        f"awk '{{print $1}}' {path} 2>/dev/null || true",
        timeout=30,
    ).stdout.strip()
    if not original:
        raise RuntimeError(f"{host}: no {path}; not a bond interface")
    ORIG_BOND[host] = original
    if original != wanted:
        call_on(
            host,
            f"printf '%s\\n' {shlex.quote(wanted)} > {path}",
            timeout=30,
            check=True,
        )
        actual = call_on(
            host, f"awk '{{print $1}}' {path}", timeout=30, check=True
        ).stdout.strip()
        if actual != wanted:
            raise RuntimeError(
                f"{host}: bond xmit_hash_policy is {actual}, wanted {wanted}"
            )
        print(
            f"BOND tuned host={host} xmit_hash_policy {original} -> {actual}",
            flush=True,
        )
    return original


def restore_bond(host):
    original = ORIG_BOND.pop(host, None)
    if not original:
        return
    path = bond_hash_path()
    try:
        call_on(
            host,
            f"printf '%s\\n' {shlex.quote(original)} > {path}",
            timeout=30,
        )
        current = call_on(
            host, f"awk '{{print $1}}' {path} 2>/dev/null || true", timeout=30
        ).stdout.strip()
        print(
            f"BOND restored host={host} xmit_hash_policy={current}",
            flush=True,
        )
    except Exception as error:
        print(f"BOND restore failed host={host}: {error}", flush=True)


def prepare(cases, out_dir):
    global ORIG_CC, ORIG_SYSCTL
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "logs").mkdir(exist_ok=True)
    env = {}
    qsha = {}
    rmem = int(CFG.get("rmem_max_bytes", 268435456))
    for host in HOSTS:
        clear_netem(host)
        call_on(
            host,
            f"mkdir -p {shlex.quote(workdir())} {shlex.quote(CFG['source_dir'])}",
            timeout=60,
            check=True,
        )
        call_on(
            host,
            f"test -x {shlex.quote(CFG['qsync_bin'])} && echo ok",
            timeout=30,
            check=True,
        )
        bond_initial = tune_bond(host)
        env[host] = collect_env(host)
        if bond_initial:
            env[host]["bond_xmit_hash_policy_initial"] = bond_initial
        qsha[host] = env[host]["qsync_sha256"]
        ORIG_SYSCTL[host] = call_on(
            host,
            "sysctl -n net.core.rmem_max net.core.wmem_max 2>/dev/null || true",
            timeout=30,
        ).stdout.split()
        call_on(
            host,
            f"sysctl -w net.core.rmem_max={rmem} net.core.wmem_max={rmem} >/dev/null",
            timeout=30,
            check=True,
        )
        ORIG_CC[host] = call_on(
            host,
            "sysctl -n net.ipv4.tcp_congestion_control",
            timeout=30,
            check=True,
        ).stdout.strip()
        env[host]["tcp_cc_initial"] = ORIG_CC[host]
        env[host]["sysctl_orig"] = ORIG_SYSCTL[host]
        upload_text(host, "/tmp/qsync-hb-sampler.sh", SAMPLER_SCRIPT)

    if len(set(qsha.values())) != 1:
        raise RuntimeError(f"qsync binary hashes differ: {qsha}")

    sizes_by_host = {}
    for case in cases:
        sizes_by_host.setdefault(case["sender"], set()).add(case["size_mib"])
    source_jobs = [
        (host, size_mib)
        for host, sizes in sizes_by_host.items()
        for size_mib in sorted(sizes)
    ]
    if len(source_jobs) > 1:
        from concurrent.futures import ThreadPoolExecutor

        with ThreadPoolExecutor(max_workers=len(source_jobs)) as pool:
            futures = [
                pool.submit(ensure_source, host, size_mib)
                for host, size_mib in source_jobs
            ]
            for future in futures:
                future.result()
    else:
        for host, size_mib in source_jobs:
            ensure_source(host, size_mib)

    (out_dir / "env.json").write_text(json.dumps(env, indent=2))
    print(
        "prepared env:",
        json.dumps(
            {
                h: {
                    "kernel": env[h]["kernel"],
                    "qsync_sha256": env[h]["qsync_sha256"],
                    "qsync_version": env[h]["qsync_version"],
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
        call_on(
            host,
            f"tc qdisc del dev {shlex.quote(CFG['iface'])} root 2>/dev/null; true",
            timeout=30,
        )
    except Exception:
        pass


def apply_netem(host, case):
    clear_netem(host)
    if not case.get("delay_ms") and not case.get("loss_pct") and not case.get("rate"):
        return
    if case.get("gemodel"):
        loss = f"loss gemodel {case['gemodel']}"
    else:
        loss = f"loss {case.get('loss_pct', 0):g}%"
    limit = int(CFG.get("netem_limit", 100000))
    netem = f"netem delay {case['delay_ms']}ms {loss} limit {limit}"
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
            f"u32 match ip protocol 17 0xff match ip dport {port + offset} 0xffff "
            f"flowid 1:3"
        )
    for command in commands:
        call_on(host, command, timeout=30, check=True)


def set_tcp_cc(host, cc):
    available = call_on(
        host,
        "sysctl -n net.ipv4.tcp_available_congestion_control",
        timeout=30,
        check=True,
    ).stdout
    if cc not in available.split():
        raise RuntimeError(f"{host} has no {cc}: {available.strip()}")
    call_on(
        host,
        f"sysctl -w net.ipv4.tcp_congestion_control={shlex.quote(cc)} >/dev/null",
        timeout=30,
        check=True,
    )


def qsync_command(case, protocol, src, dst, persistent_socket=None):
    sender = case["sender"]
    receiver = other_host(sender)
    target = f"{CFG['hosts'][receiver]['ssh']}:{dst}"
    port = CFG["data_port"]
    connections = max(int(case.get("quic_connections", 1)), 1)
    width = 1 if protocol == "tcp" else connections
    parallel = int(case.get("parallel", CFG["tcp"]["parallel"]))
    if persistent_socket:
        if connections > parallel:
            raise RuntimeError(
                f"persistent quic_connections={connections} exceeds parallel={parallel}"
            )
        values = [
            CFG["qsync_bin"],
            "send",
            src,
            target,
            "--remote-bin",
            CFG["qsync_bin"],
            "--parallel",
            str(parallel),
            "--protocol",
            protocol,
            "--overwrite",
            "--server-socket",
            persistent_socket,
        ]
    else:
        values = [
            CFG["qsync_bin"],
            "send",
            src,
            target,
            "--remote-bin",
            CFG["qsync_bin"],
            "--port-range",
            f"{port}-{port + width - 1}",
            "--parallel",
            str(parallel),
            "--protocol",
            protocol,
            "--overwrite",
        ]
    if "chunk_mib" in case:
        values.extend(["--chunk-size", f"{int(case['chunk_mib'])}MiB"])
    if "inflight" in case:
        values.extend(["--inflight-chunks", str(int(case["inflight"]))])
    if "quic_connections" in case and not persistent_socket:
        values.extend(["--quic-connections", str(connections)])
    if "quic_udp_buffer_mib" in case or "quic_udp_buffer_mib" in CFG:
        values.extend(
            [
                "--quic-udp-buffer",
                f"{case_quic_udp_buffer_mib(case)}MiB",
            ]
        )
    if CFG.get("tcp_socket_buffer_mib") is not None:
        values.extend(
            ["--tcp-socket-buffer", f"{int(CFG['tcp_socket_buffer_mib'])}MiB"]
        )
    command = " ".join(shlex.quote(value) for value in values)
    sender_cpus = CFG.get("sender_cpu_affinity") or CFG.get("cpu_affinity")
    if sender_cpus:
        command = cpu_prefix(sender_cpus) + command
    return command


def start_sampler(host, tag):
    out = f"/tmp/qsync-hb-{tag}.metrics"
    stop = f"/tmp/qsync-hb-{tag}.stop"
    log = f"/tmp/qsync-hb-{tag}.sampler.log"
    command = (
        f"rm -f {shlex.quote(stop)} {shlex.quote(out)} {shlex.quote(out + '.start')}; "
        "nohup bash /tmp/qsync-hb-sampler.sh "
        f"{shlex.quote(CFG['proc_name'])} {shlex.quote(CFG['iface'])} "
        f"{shlex.quote(out)} {shlex.quote(stop)} > {shlex.quote(log)} 2>&1 < /dev/null & "
        "echo $!"
    )
    call_on(host, command, timeout=30, check=True)


def stop_sampler(host, tag, out_dir, role):
    out = f"/tmp/qsync-hb-{tag}.metrics"
    stop = f"/tmp/qsync-hb-{tag}.stop"
    command = (
        f"touch {shlex.quote(stop)}; sleep 0.8; "
        f"cat {shlex.quote(out)} 2>/dev/null || true"
    )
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
        first_ns = last_ns = hz = 0
        first_u = first_s = last_u = last_s = 0
    if last_ns > first_ns and hz > 0 and last_u >= first_u and last_s >= first_s:
        elapsed = (last_ns - first_ns) / 1e9
        user_s = (last_u - first_u) / hz
        sys_s = (last_s - first_s) / hz
        result[prefix + "cpu_user_s"] = round(user_s, 3)
        result[prefix + "cpu_sys_s"] = round(sys_s, 3)
        result[prefix + "cpu_pct"] = (
            round((user_s + sys_s) / elapsed * 100.0, 1) if elapsed > 0 else ""
        )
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
        short = field[6:]
        start = values.get(f"{field}_start")
        end = values.get(f"{field}_end")
        try:
            if start is not None and end is not None:
                diff = int(end) - int(start)
                if diff >= 0:
                    result[prefix + short] = diff
        except ValueError:
            pass
    try:
        irq_start = int(values.get("irq_events_start", "0"))
        irq_end = int(values.get("irq_events_end", "0"))
        if irq_end >= irq_start and "irq_events_start" in values:
            result[prefix + "irq_events"] = irq_end - irq_start
    except ValueError:
        pass
    for nic_key in (
        "rx_errors",
        "rx_drops",
        "rx_discards",
        "rx_buf_errors",
        "tx_errors",
        "tx_discards",
        "tx_drops",
        "missed_irqs",
        "rx_l4_csum_errors",
    ):
        start = values.get(f"{nic_key}_start")
        end = values.get(f"{nic_key}_end")
        try:
            if start is not None and end is not None:
                diff = int(end) - int(start)
                if diff >= 0:
                    result[prefix + "nic_" + nic_key] = diff
        except ValueError:
            pass
    slave_values = {}
    for key, value in values.items():
        match = re.match(
            r"^slave_(.+)_(rx_bytes|rx_packets|rx_errs|rx_drop|"
            r"tx_bytes|tx_packets|tx_errs|tx_drop)_(start|end)$",
            key,
        )
        if match:
            dev, field, pos = match.groups()
            slave_values.setdefault(dev, {})[f"{field}_{pos}"] = value
    slaves = {}
    for dev in sorted(slave_values):
        raw = slave_values[dev]
        deltas = {}
        for field in (
            "rx_bytes",
            "rx_packets",
            "rx_errs",
            "rx_drop",
            "tx_bytes",
            "tx_packets",
            "tx_errs",
            "tx_drop",
        ):
            start = raw.get(field + "_start")
            end = raw.get(field + "_end")
            try:
                diff = int(end) - int(start)
            except (TypeError, ValueError):
                continue
            if diff >= 0:
                deltas[field] = diff
        if deltas:
            slaves[dev] = deltas
    if slaves:
        result[prefix + "slave_netdev"] = json.dumps(slaves, sort_keys=True)
    return result


def base_row(case, run_index, protocol, phase):
    sender = case["sender"]
    receiver = other_host(sender)
    direction = "fwd" if sender == HOSTS[0] else "rev"
    return {
        "case": case["name"],
        "run": run_index,
        "phase": phase,
        "sender": sender,
        "receiver": receiver,
        "direction": direction,
        "protocol": protocol,
        "selected": "",
        "server_transport": "",
        "auto_bbr": "",
        "rtt_ms": "",
        "handshake_lost_packets": "",
        "quic_connections": int(case.get("quic_connections", 1)),
        "parallel": int(case.get("parallel", CFG["tcp"]["parallel"])),
        "tcp_socket_buffer_mib": CFG.get("tcp_socket_buffer_mib", ""),
        "chunk_mib": "",
        "inflight": "",
        "quic_udp_buffer_mib": case_quic_udp_buffer_mib(case),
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
    selected = SELECTED_RE.search(text)
    if selected:
        row["server_transport"] = selected.group(2)
        row["auto_bbr"] = selected.group(3) == "true"
        row["selected"] = selected.group(4)
    auto = AUTO_RE.search(text)
    if auto:
        row["rtt_ms"] = round(float(auto.group(1)), 3)
        row["handshake_lost_packets"] = int(auto.group(2))
        row["selected"] = auto.group(3)
    if not row["selected"]:
        row["selected"] = {"tcp": "Tcp", "quic": "Quic"}.get(row["protocol"], "")
    if "chunk_mib" in case:
        row["chunk_mib"] = case["chunk_mib"]
    elif row["selected"] == "Tcp":
        row["chunk_mib"] = 16
    elif row["selected"] == "Quic":
        row["chunk_mib"] = 8
    if "inflight" in case:
        row["inflight"] = case["inflight"]
    elif row["selected"] == "Tcp":
        row["inflight"] = 2
    elif row["selected"] == "Quic":
        row["inflight"] = 1
    return row


def run_case(case, protocol, run_index, phase, out_dir, args, persistent_socket=None):
    sender = case["sender"]
    receiver = other_host(sender)
    size_mib = case["size_mib"]
    size_bytes = size_mib * 1024 * 1024
    src = source_path(size_mib)
    dst = dest_path(case, receiver, protocol, phase, run_index)
    tag = safe_tag(case, protocol, phase, run_index)
    row = base_row(case, run_index, protocol, phase)
    proc_name = CFG["proc_name"]
    qlog = f"/tmp/qsync-hb-{tag}.log"

    call_on(
        receiver,
        f"rm -f {shlex.quote(dst)} {shlex.quote(dst + '.qsync.part')} "
        f"{shlex.quote(dst + '.qsync.meta')}",
        timeout=120,
        check=True,
    )
    kill_hosts = (sender,) if persistent_socket else (sender, receiver)
    for host in kill_hosts:
        call_on(
            host, f"pkill -x {shlex.quote(proc_name)} 2>/dev/null; true", timeout=30
        )

    if protocol == "tcp":
        cc = case.get("tcp_cc") or (
            "bbr" if CFG["hosts"][sender].get("bbr") else "cubic"
        )
        set_tcp_cc(sender, cc)
        row["tcp_cc"] = cc

    apply_netem(sender, case)
    sampler_started = []
    try:
        for host in (sender, receiver):
            start_sampler(host, tag)
            sampler_started.append(host)
        time.sleep(0.3)

        qcmd = qsync_command(case, protocol, src, dst, persistent_socket)
        wrapped = (
            "TIMEFORMAT='real %3R user %3U sys %3S'; "
            f"start=$(date +%s%N); {{ time {qcmd}; }} > {shlex.quote(qlog)} 2>&1; "
            "rc=$?; end=$(date +%s%N); "
            'echo "HB_RC=$rc HB_WALL_NS=$((end-start))"'
        )
        timeout = float(case.get("timeout_s", args.timeout))
        result = call_on(sender, wrapped, timeout=timeout)
        wrapper_text = result.stdout + "\n" + result.stderr
        if result.returncode == 124:
            call_on(
                sender,
                f"pkill -x {shlex.quote(proc_name)} 2>/dev/null; true",
                timeout=15,
            )
            if not persistent_socket:
                call_on(
                    receiver,
                    f"pkill -x {shlex.quote(proc_name)} 2>/dev/null; true",
                    timeout=15,
                )
            row["note"] = (row["note"] + " timeout").strip()

        for host in list(sampler_started):
            role = "sender" if host == sender else "recv"
            values = stop_sampler(host, tag, out_dir, role)
            prefix = "sender_" if host == sender else "recv_"
            row.update(parse_cpu_metrics(values, prefix))
            sampler_started.remove(host)

        log_text = call_on(
            sender, f"cat {shlex.quote(qlog)} 2>/dev/null || true", timeout=60
        ).stdout
        full_log = log_text + "\n" + wrapper_text
        (out_dir / "logs" / f"{tag}.log").write_text(full_log)
        finish_row(row, log_text, wrapper_text, case)
        if result.returncode == 124:
            row["rc"] = 124

        stat = call_on(
            receiver,
            f"stat -c %s {shlex.quote(dst)} 2>/dev/null || echo 0",
            timeout=60,
        ).stdout.strip()
        row["size_ok"] = stat.isdigit() and int(stat) == size_bytes
        verify_runs = case.get("verify_runs")
        should_verify = verify_runs is None or run_index in verify_runs
        if (
            phase == "measured"
            and case.get("verify")
            and should_verify
            and row["size_ok"]
        ):
            source_hash = source_sha256(sender, size_mib)
            dest_hash = sha256_on(receiver, dst)
            row["sha_ok"] = bool(source_hash) and source_hash == dest_hash
            if not row["sha_ok"]:
                row["note"] = (row["note"] + " sha256 mismatch").strip()
    finally:
        clear_netem(sender)
        for host in list(sampler_started):
            role = "sender" if host == sender else "recv"
            try:
                stop_sampler(host, tag, out_dir, role)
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


def write_csv(rows, path, fields=FIELDS):
    with path.open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields, extrasaction="ignore")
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
        restore_bond(host)
        if host in ORIG_CC and ORIG_CC[host]:
            try:
                call_on(
                    host,
                    "sysctl -w net.ipv4.tcp_congestion_control="
                    f"{shlex.quote(ORIG_CC[host])} >/dev/null 2>&1; true",
                    timeout=30,
                )
            except Exception:
                pass
        if host in ORIG_SYSCTL and len(ORIG_SYSCTL[host]) >= 2:
            try:
                rmem, wmem = ORIG_SYSCTL[host][0], ORIG_SYSCTL[host][1]
                call_on(
                    host,
                    f"sysctl -w net.core.rmem_max={int(rmem)} "
                    f"net.core.wmem_max={int(wmem)} >/dev/null 2>&1; true",
                    timeout=30,
                )
            except Exception:
                pass


def parse_iperf_json(text):
    data = json.loads(text)
    end = data.get("end", {})
    sent = end.get("sum_sent", {})
    rec = end.get("sum_received", {})
    error = data.get("error", "")
    return {
        "mib_s_sent": round(float(sent.get("bits_per_second", 0)) / 8 / (1024 * 1024), 2)
        if sent
        else "",
        "mib_s_received": round(float(rec.get("bits_per_second", 0)) / 8 / (1024 * 1024), 2)
        if rec
        else "",
        "retransmits": sent.get("retransmits", ""),
        "bytes": rec.get("bytes", sent.get("bytes", "")),
        "error": error,
    }


def read_netdev_counters(host):
    iface = CFG["iface"]
    command = (
        f"devs=$(cat /sys/class/net/{shlex.quote(iface)}/bonding/slaves 2>/dev/null); "
        f"[ -z \"$devs\" ] && devs={shlex.quote(iface)}; "
        "for d in $devs; do "
        "awk -v d=\"$d\" '{line=$0; sub(/^[ \\t]+/, \"\", line); "
        "if (index(line, d \":\") == 1) {sub(/^[^:]*:/, \"\", line); "
        "print d, line}}' /proc/net/dev; "
        "done"
    )
    result = call_on(host, command, timeout=30)
    values = {}
    for line in result.stdout.splitlines():
        parts = line.split()
        if len(parts) < 13:
            continue
        try:
            values[parts[0]] = {
                "rx_bytes": int(parts[1]),
                "rx_packets": int(parts[2]),
                "rx_drop": int(parts[4]),
                "tx_bytes": int(parts[9]),
                "tx_packets": int(parts[10]),
                "tx_drop": int(parts[12]),
            }
        except ValueError:
            continue
    return values


def netdev_delta(before, after):
    delta = {}
    for dev, cur in sorted(after.items()):
        prev = before.get(dev)
        if not prev:
            continue
        entry = {}
        for key in ("rx_bytes", "rx_packets", "rx_drop", "tx_bytes", "tx_packets", "tx_drop"):
            diff = cur.get(key, 0) - prev.get(key, 0)
            if diff >= 0:
                entry[key] = diff
        if entry:
            delta[dev] = entry
    return delta


def run_link_baseline(out_dir, args):
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "link-baseline").mkdir(exist_ok=True)
    iperf = CFG.get("iperf3", {})
    iperf_cpus = iperf.get("cpu_affinity")
    port = int(iperf.get("port", 4433))
    seconds = int(iperf.get("seconds", 8))
    omit = int(iperf.get("omit", 2))
    parallels = [int(p) for p in iperf.get("parallels", [1, 8, 32])]
    pairs = [
        ("fwd", HOSTS[0], HOSTS[1]),
        ("rev", HOSTS[1], HOSTS[0]),
    ]
    total = len(pairs) * len(parallels)
    started_at = now_iso()
    update_status(
        out_dir,
        "starting",
        started_at=started_at,
        output_dir=str(out_dir),
        control_host=CONTROL_HOST,
        total_runs=total,
        mode="link-baseline",
    )
    env = {}
    rows = []
    try:
        for host in HOSTS:
            clear_netem(host)
            bond_initial = tune_bond(host)
            env[host] = collect_env(host)
            if bond_initial:
                env[host]["bond_xmit_hash_policy_initial"] = bond_initial
            env[host]["iperf3_version"] = call_on(
                host, "iperf3 --version 2>&1 | head -1", timeout=30
            ).stdout.strip()
        (out_dir / "env.json").write_text(json.dumps(env, indent=2))
        for direction, sender, receiver in pairs:
            target_ip = CFG["hosts"][receiver]["ip"]
            log_path = f"/tmp/qsync-hb-iperf-{direction}.log"
            call_on(
                receiver,
                f"pkill -f 'iperf3 -s -p {port}' 2>/dev/null; true",
                timeout=30,
            )
            start = call_on(
                receiver,
                f"nohup {cpu_prefix(iperf_cpus)}iperf3 -s -p {port} "
                f"> {shlex.quote(log_path)} 2>&1 < /dev/null & echo $!",
                timeout=30,
                check=True,
            )
            pid = start.stdout.strip().splitlines()[-1] if start.stdout.strip() else ""
            time.sleep(1.0)
            try:
                for parallel in parallels:
                    update_status(
                        out_dir,
                        "running",
                        started_at=started_at,
                        current_direction=direction,
                        current_parallel=parallel,
                        completed_rows=len(rows),
                        total_runs=total,
                        mode="link-baseline",
                    )
                    cmd = (
                        f"{cpu_prefix(iperf_cpus)}iperf3 -c "
                        f"{shlex.quote(target_ip)} -p {port} "
                        f"-P {parallel} -t {seconds} -O {omit} -J"
                    )
                    sender_before = read_netdev_counters(sender)
                    receiver_before = read_netdev_counters(receiver)
                    result = call_on(sender, cmd, timeout=seconds + 60)
                    sender_after = read_netdev_counters(sender)
                    receiver_after = read_netdev_counters(receiver)
                    raw_name = f"{direction}-p{parallel}.json"
                    (out_dir / "link-baseline" / raw_name).write_text(
                        result.stdout + result.stderr
                    )
                    row = {
                        "direction": direction,
                        "sender": sender,
                        "receiver": receiver,
                        "parallel": parallel,
                        "seconds": seconds,
                        "omit": omit,
                        "rc": result.returncode,
                        "mib_s_sent": "",
                        "mib_s_received": "",
                        "retransmits": "",
                        "bytes": "",
                        "sender_slave_netdev": json.dumps(
                            netdev_delta(sender_before, sender_after),
                            sort_keys=True,
                        ),
                        "receiver_slave_netdev": json.dumps(
                            netdev_delta(receiver_before, receiver_after),
                            sort_keys=True,
                        ),
                        "error": "",
                    }
                    try:
                        row.update(parse_iperf_json(result.stdout))
                    except Exception as error:
                        row["error"] = f"parse: {error}"
                    rows.append(row)
                    write_csv(rows, out_dir / "link-baseline.csv", LINK_FIELDS)
                    (out_dir / "link-baseline.json").write_text(
                        json.dumps(rows, indent=2)
                    )
                    print(
                        f"LINK {direction} p={parallel}: "
                        f"{row['mib_s_received'] or '-'} MiB/s rc={row['rc']} "
                        f"sender_slaves={row['sender_slave_netdev']} "
                        f"receiver_slaves={row['receiver_slave_netdev']}",
                        flush=True,
                    )
            finally:
                if pid:
                    call_on(
                        receiver,
                        f"kill {shlex.quote(pid)} 2>/dev/null; "
                        f"sleep 0.3; kill -9 {shlex.quote(pid)} 2>/dev/null; true",
                        timeout=30,
                    )
                call_on(
                    receiver,
                    f"pkill -f 'iperf3 -s -p {port}' 2>/dev/null; true",
                    timeout=30,
                )
        write_csv(rows, out_dir / "link-baseline.csv", LINK_FIELDS)
        update_status(
            out_dir,
            "finished",
            started_at=started_at,
            completed_rows=len(rows),
            total_runs=total,
            finished_at=now_iso(),
            mode="link-baseline",
        )
        return 0
    except Exception as error:
        update_status(
            out_dir,
            "failed",
            started_at=started_at,
            completed_rows=len(rows),
            total_runs=total,
            error=str(error),
            traceback=traceback.format_exc(),
            mode="link-baseline",
        )
        raise
    finally:
        for host in HOSTS:
            restore_bond(host)


def remote_main(args):
    global CFG, CONTROL_HOST, HOSTS
    CFG = json.loads(Path(args.config).read_text())
    CONTROL_HOST = CFG.get("control_host") or list(CFG["hosts"].keys())[0]
    HOSTS = list(CFG["hosts"].keys())
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    if args.link_baseline:
        return run_link_baseline(out_dir, args)
    (out_dir / "logs").mkdir(exist_ok=True)
    cases = filter_cases(CFG["cases"], args)
    if not cases:
        print("no matching cases", file=sys.stderr)
        return 2
    persistent = persistent_mode()
    server_mode = "persistent" if persistent else "oneshot"
    if persistent:
        groups = build_persistent_groups(cases)
        warmups = [item for group in groups for item in group["warmups"]]
        measured = [item for group in groups for item in group["measured"]]
    else:
        groups = []
        warmups, measured = build_schedule(cases)
    total_runs = len(measured)
    total_warmup = len(warmups)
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
        total_warmup=total_warmup,
        mode="qsync",
        server_mode=server_mode,
    )
    rows = []
    try:
        prepare(cases, out_dir)
        if persistent:
            for group in groups:
                receiver = group["receiver"]
                transport = group["transport"]
                connections = int(group.get("quic_connections", 1))
                udp_buffer = int(group.get("quic_udp_buffer_mib", 64))
                socket_path = control_socket_path(
                    receiver, transport, connections, udp_buffer
                )
                update_status(
                    out_dir,
                    "running",
                    started_at=started_at,
                    current_action="start_server",
                    group_receiver=receiver,
                    group_transport=transport,
                    group_quic_connections=connections,
                    group_quic_udp_buffer_mib=udp_buffer,
                    completed_rows=len(rows),
                    total_runs=total_runs,
                    total_warmup=total_warmup,
                    mode="qsync",
                    server_mode=server_mode,
                )
                try:
                    start_persistent_server(
                        receiver, transport, socket_path, connections, udp_buffer
                    )
                    for case, protocol, run_index, phase in group["warmups"]:
                        update_status(
                            out_dir,
                            "warmup",
                            started_at=started_at,
                            current_case=case["name"],
                            current_protocol=protocol,
                            current_run=run_index,
                            current_phase=phase,
                            group_receiver=receiver,
                            group_transport=transport,
                            completed_rows=len(rows),
                            total_runs=total_runs,
                            total_warmup=total_warmup,
                            mode="qsync",
                            server_mode=server_mode,
                        )
                        row = run_case(
                            case,
                            protocol,
                            run_index,
                            phase,
                            out_dir,
                            args,
                            persistent_socket=socket_path,
                        )
                        print(
                            f"WARMUP {row['case']} {row['protocol']} run {row['run']}: "
                            f"{row['selected'] or '-'} {row['mib_s'] or '-'} MiB/s "
                            f"rc={row['rc']} size_ok={row['size_ok']}",
                            flush=True,
                        )
                        if row["rc"] != 0 or not row["size_ok"]:
                            raise RuntimeError(f"warm-up failed: {row}")
                    for case, protocol, run_index, phase in group["measured"]:
                        update_status(
                            out_dir,
                            "running",
                            started_at=started_at,
                            current_case=case["name"],
                            current_protocol=protocol,
                            current_run=run_index,
                            current_phase=phase,
                            group_receiver=receiver,
                            group_transport=transport,
                            completed_rows=len(rows),
                            total_runs=total_runs,
                            total_warmup=total_warmup,
                            mode="qsync",
                            server_mode=server_mode,
                        )
                        try:
                            row = run_case(
                                case,
                                protocol,
                                run_index,
                                phase,
                                out_dir,
                                args,
                                persistent_socket=socket_path,
                            )
                        except RuntimeError as error:
                            row = base_row(case, run_index, protocol, phase)
                            row["note"] = (row["note"] + f" {error}").strip()
                        rows.append(row)
                        write_csv(rows, out_dir / "results.csv")
                        with (out_dir / "results.jsonl").open("a") as handle:
                            handle.write(json.dumps(row) + "\n")
                        print(
                            f"{row['case']} {row['protocol']} run {row['run']}: "
                            f"{row['selected'] or '-'} {row['mib_s'] or '-'} MiB/s "
                            f"rc={row['rc']} size_ok={row['size_ok']} sha_ok={row['sha_ok']}",
                            flush=True,
                        )
                except Exception:
                    try:
                        stop_persistent_server(receiver, socket_path)
                    except Exception as stop_error:
                        print(
                            f"persistent server cleanup failed: {stop_error}",
                            flush=True,
                        )
                    raise
                else:
                    stop_persistent_server(receiver, socket_path)
        else:
            for case, protocol, run_index, phase in warmups:
                update_status(
                    out_dir,
                    "warmup",
                    started_at=started_at,
                    current_case=case["name"],
                    current_protocol=protocol,
                    current_run=run_index,
                    current_phase=phase,
                    completed_rows=0,
                    total_runs=total_runs,
                    total_warmup=total_warmup,
                    mode="qsync",
                    server_mode=server_mode,
                )
                row = run_case(case, protocol, run_index, phase, out_dir, args)
                print(
                    f"WARMUP {row['case']} {row['protocol']} run {row['run']}: "
                    f"{row['selected'] or '-'} {row['mib_s'] or '-'} MiB/s "
                    f"rc={row['rc']} size_ok={row['size_ok']}",
                    flush=True,
                )
                if row["rc"] != 0 or not row["size_ok"]:
                    raise RuntimeError(f"warm-up failed: {row}")
            for case, protocol, run_index, phase in measured:
                update_status(
                    out_dir,
                    "running",
                    started_at=started_at,
                    current_case=case["name"],
                    current_protocol=protocol,
                    current_run=run_index,
                    current_phase=phase,
                    completed_rows=len(rows),
                    total_runs=total_runs,
                    total_warmup=total_warmup,
                    mode="qsync",
                    server_mode=server_mode,
                )
                try:
                    row = run_case(case, protocol, run_index, phase, out_dir, args)
                except RuntimeError as error:
                    row = base_row(case, run_index, protocol, phase)
                    row["note"] = (row["note"] + f" {error}").strip()
                rows.append(row)
                write_csv(rows, out_dir / "results.csv")
                with (out_dir / "results.jsonl").open("a") as handle:
                    handle.write(json.dumps(row) + "\n")
                print(
                    f"{row['case']} {row['protocol']} run {row['run']}: "
                    f"{row['selected'] or '-'} {row['mib_s'] or '-'} MiB/s "
                    f"rc={row['rc']} size_ok={row['size_ok']} sha_ok={row['sha_ok']}",
                    flush=True,
                )
        update_status(
            out_dir,
            "finished",
            started_at=started_at,
            completed_rows=len(rows),
            total_runs=total_runs,
            total_warmup=total_warmup,
            finished_at=now_iso(),
            mode="qsync",
            server_mode=server_mode,
        )
        return 0
    except Exception as error:
        update_status(
            out_dir,
            "failed",
            started_at=started_at,
            completed_rows=len(rows),
            total_runs=total_runs,
            total_warmup=total_warmup,
            error=str(error),
            traceback=traceback.format_exc(),
            mode="qsync",
            server_mode=server_mode,
        )
        raise
    finally:
        restore_all()


def local_dry_run(args):
    global CFG, HOSTS
    cfg = load_merged_config(args.config)
    CFG = cfg
    HOSTS = list(cfg["hosts"].keys())
    if args.link_baseline:
        iperf = cfg.get("iperf3", {})
        hosts = list(cfg["hosts"].keys())
        for direction, sender, receiver in (
            ("fwd", hosts[0], hosts[1]),
            ("rev", hosts[1], hosts[0]),
        ):
            for parallel in iperf.get("parallels", [1, 8, 32]):
                print(
                    f"LINK {direction}: sender={sender} receiver={receiver} "
                    f"parallel={parallel} seconds={iperf.get('seconds', 8)} "
                    f"omit={iperf.get('omit', 2)}"
                )
        return 0
    cases = filter_cases(cfg["cases"], args)
    if persistent_mode():
        for group in build_persistent_groups(cases):
            print(
                f"GROUP receiver={group['receiver']} "
                f"transport={group['transport']} "
                f"quic_connections={group.get('quic_connections', 1)} "
                f"quic_udp_buffer={group.get('quic_udp_buffer_mib', 64)}MiB"
            )
            items = group["warmups"] + group["measured"]
            for case, protocol, run_index, phase in items:
                print(
                    f"{phase:8s} {case['name']}: sender={case['sender']} "
                    f"size={case['size_mib']}mib delay={case['delay_ms']}ms "
                    f"loss={case['loss_pct']:g}% rate={case.get('rate')} "
                    f"protocol={protocol} run={run_index}"
                )
        return 0
    warmups, measured = build_schedule(cases)
    for case, protocol, run_index, phase in warmups + measured:
        print(
            f"{phase:8s} {case['name']}: sender={case['sender']} "
            f"size={case['size_mib']}mib delay={case['delay_ms']}ms "
            f"loss={case['loss_pct']:g}% rate={case.get('rate')} "
            f"protocol={protocol} run={run_index}"
        )
    return 0


def remote_dirs(cfg):
    rdir = cfg.get("remote_dir") or REMOTE_DIR
    rout = cfg.get("remote_out") or f"{rdir}/out"
    return rdir, rout


def local_launch(args):
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    remote_dir, remote_out = remote_dirs(cfg)
    script_text = Path(__file__).read_text()
    merged_text = json.dumps(cfg, indent=2)
    local_ssh(target, f"mkdir -p {shlex.quote(remote_dir)}", timeout=60, check=True)
    local_ssh(
        target,
        f"cat > {shlex.quote(remote_dir + '/run_m9_hb.py')}",
        timeout=60,
        input_data=script_text,
        check=True,
    )
    local_ssh(
        target,
        f"cat > {shlex.quote(remote_dir + '/config.json')}",
        timeout=60,
        input_data=merged_text,
        check=True,
    )
    remote_args = [
        "--remote-exec",
        "--config",
        "config.json",
        "--out-dir",
        shlex.quote(remote_out),
        "--timeout",
        str(args.timeout),
    ]
    if args.link_baseline:
        remote_args.append("--link-baseline")
    if args.cases:
        remote_args.extend(["--cases", shlex.quote(args.cases)])
    if args.protocols:
        remote_args.extend(["--protocols", shlex.quote(args.protocols)])
    if args.keep_outputs:
        remote_args.append("--keep-outputs")
    args_text = " ".join(remote_args)
    launch = (
        f"cd {shlex.quote(remote_dir)} && rm -f run.pid run.log && "
        f"rm -rf {shlex.quote(remote_out)} && mkdir -p {shlex.quote(remote_out)}; "
        "(if command -v setsid >/dev/null 2>&1; then "
        f"nohup setsid /usr/bin/python run_m9_hb.py {args_text} "
        "> run.log 2>&1 < /dev/null & "
        "else "
        f"nohup /usr/bin/python run_m9_hb.py {args_text} "
        "> run.log 2>&1 < /dev/null & "
        "fi; echo $! > run.pid); cat run.pid"
    )
    result = local_ssh(target, launch, timeout=60, check=True)
    pid = result.stdout.strip().splitlines()[-1] if result.stdout.strip() else ""
    print(f"launched remote queue pid={pid} dir={remote_dir} out={remote_out}")
    return 0


def local_status(args):
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    remote_dir, remote_out = remote_dirs(cfg)
    command = (
        f"if [ -f {shlex.quote(remote_out + '/status.json')} ]; then "
        f"cat {shlex.quote(remote_out + '/status.json')}; "
        "else echo '{\"state\":\"no-status\"}'; fi; "
        "echo '--- log tail ---'; "
        f"tail -n {int(args.tail)} {shlex.quote(remote_dir + '/run.log')} "
        "2>/dev/null || true"
    )
    result = local_ssh(target, command, timeout=60)
    print(result.stdout)
    return 0


def local_fetch(args):
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    remote_dir, remote_out = remote_dirs(cfg)
    command = f"tar -C {shlex.quote(remote_out)} -czf - ."
    result = subprocess.run(
        ["ssh", *SSH_OPTS, target, command],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
    )
    if result.returncode != 0:
        raise RuntimeError(result.stderr.decode(errors="replace"))
    dest = Path(args.fetch).resolve()
    dest.mkdir(parents=True, exist_ok=True)
    with tarfile.open(fileobj=io.BytesIO(result.stdout), mode="r:gz") as archive:
        archive.extractall(dest)
    print(f"fetched {remote_out} -> {dest}")
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG))
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--launch", action="store_true")
    parser.add_argument("--status", action="store_true")
    parser.add_argument("--fetch", default="")
    parser.add_argument("--remote-exec", action="store_true")
    parser.add_argument("--link-baseline", action="store_true")
    parser.add_argument("--out-dir", default=REMOTE_OUT)
    parser.add_argument("--cases", default="")
    parser.add_argument("--protocols", default="")
    parser.add_argument("--timeout", type=float, default=2400.0)
    parser.add_argument("--tail", type=int, default=30)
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
