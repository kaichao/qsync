#!/usr/bin/env python3
"""M9 D3: release-validation matrix for the multi-connection QUIC path.

The real qsync binary runs on the sender host and starts `qsync server` over
SSH. netem is attached to the sender's eno5 egress and matches both TCP and
every QUIC UDP port, so both transports see the same delay/loss/rate. The
sender's tmpfs source and the receiver's tmpfs destination are used for every
cell; no disk or /data path is involved.

D3 adds receiver-side process CPU/RSS, per-thread CPU peaks, and UDP error
delta sampling while preserving the D2 runner and its output.

Typical use:
  python3 -I experiments/scripts/run_m9_d3.py --dry-run
  python3 -I experiments/scripts/run_m9_d3.py --cases D3-LAN --repeat 1
"""

from __future__ import annotations

import argparse
import base64
import csv
import json
import re
import shlex
import statistics
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CONFIG = ROOT / "experiments" / "configs" / "m9-d3.json"
RESULTS = ROOT / "experiments" / "results" / "m9-d3"

SUMMARY_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
TIMING_RE = re.compile(r"real\s+([\d.]+)\s+user\s+([\d.]+)\s+sys\s+([\d.]+)")
SELECTED_RE = re.compile(
    r"data transport selected.*?protocol=(\w+).*?server_transport=(\w+)"
    r".*?auto_bbr=(true|false).*?transport=(\w+)"
)
AUTO_RE = re.compile(
    r"auto selected data transport.*?rtt_ms=([\d.]+)"
    r".*?handshake_lost_packets=(\d+).*?transport=(\w+)"
)
PEAK_RE = re.compile(r"D3_PEAK_RSS_KIB=(\d+)")
THREAD_RE = re.compile(r"D3_THREAD_MAX=([\d.]+)")
QUIC_THREAD_RE = re.compile(r"D3_QUIC_THREAD_MAX=([\d.]+)")
RC_RE = re.compile(r"D3_RC=(\d+)")
ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")

SAMPLER_STOP = "/tmp/qsync-d3-recv.stop"
SAMPLER_OUT = "/tmp/qsync-d3-recv.metrics"
SAMPLER_SCRIPT_PATH = "/tmp/qsync-d3-sampler.sh"
SAMPLER_SCRIPT = r'''#!/bin/bash
proc_name="${1:-qsync-d3}"
out="${2:-/tmp/qsync-d3-recv.metrics}"
stop="/tmp/qsync-d3-recv.stop"
rm -f "$stop" "$out"
first_ticks=0
first_ns=0
last_ticks=0
last_ns=0
peak_rss=0
thread_max=0
samples=0
read_udp() {
  awk '/^Udp:/ {if (++n == 2) print $3, $6, $7}' /proc/net/snmp
}
set -- $(read_udp)
udp_in_start="${1:-0}"
udp_rcv_start="${2:-0}"
udp_snd_start="${3:-0}"
while [ ! -f "$stop" ]; do
  for pid in $(pgrep -x "$proc_name" 2>/dev/null); do
    [ -r "/proc/$pid/stat" ] || continue
    ticks=$(awk '{print $14 + $15}' "/proc/$pid/stat" 2>/dev/null)
    [ -n "$ticks" ] || continue
    now=$(date +%s%N)
    if [ "$first_ticks" -eq 0 ]; then
      first_ticks=$ticks
      first_ns=$now
    fi
    last_ticks=$ticks
    last_ns=$now
    rss=$(awk '/^VmHWM:/ {print $2}' "/proc/$pid/status" 2>/dev/null)
    if [ -n "$rss" ] && [ "$rss" -gt "$peak_rss" ]; then peak_rss=$rss; fi
    tmax=$(ps -L -o pcpu=,comm= -p "$pid" 2>/dev/null | awk '$2 ~ /^qsync/ {if ($1 > m) m = $1} END {print m + 0}')
    if [ -n "$tmax" ]; then
      if awk -v a="$tmax" -v b="$thread_max" 'BEGIN {exit !(a > b)}'; then
        thread_max=$tmax
      fi
    fi
    samples=$((samples + 1))
  done
  sleep 0.2
done
set -- $(read_udp)
udp_in_end="${1:-0}"
udp_rcv_end="${2:-0}"
udp_snd_end="${3:-0}"
{
  echo "first_ticks=$first_ticks"
  echo "last_ticks=$last_ticks"
  echo "first_ns=$first_ns"
  echo "last_ns=$last_ns"
  echo "hz=$(getconf CLK_TCK)"
  echo "peak_rss_kib=$peak_rss"
  echo "thread_pcpu_max=$thread_max"
  echo "samples=$samples"
  echo "udp_in_errors_start=$udp_in_start"
  echo "udp_in_errors_end=$udp_in_end"
  echo "udp_rcvbuf_errors_start=$udp_rcv_start"
  echo "udp_rcvbuf_errors_end=$udp_rcv_end"
  echo "udp_sndbuf_errors_start=$udp_snd_start"
  echo "udp_sndbuf_errors_end=$udp_snd_end"
} > "$out"
'''

FIELDS = [
    "case",
    "run",
    "sender",
    "receiver",
    "protocol",
    "quic_connections",
    "quic_udp_buffer_mib",
    "selected",
    "server_transport",
    "auto_bbr",
    "rtt_ms",
    "handshake_lost_packets",
    "size_mib",
    "delay_ms",
    "loss_pct",
    "gemodel",
    "rate",
    "tcp_cc",
    "rc",
    "wall_s",
    "mib_s",
    "cpu_user_s",
    "cpu_sys_s",
    "cpu_pct",
    "peak_rss_kib",
    "sender_thread_pcpu_max",
    "sender_quic_thread_pcpu_max",
    "recv_cpu_pct",
    "recv_peak_rss_kib",
    "recv_thread_pcpu_max",
    "udp_in_errors",
    "udp_rcvbuf_errors",
    "udp_sndbuf_errors",
    "size_ok",
    "sha_ok",
    "note",
]

CFG: dict = {}
ORIG_CC: dict[str, str] = {}
SOURCE_HASH: dict[tuple[str, int], str] = {}


def run(command, timeout, check=False):
    try:
        result = subprocess.run(
            command,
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


def ssh(host, command, timeout=120.0, check=False):
    target = CFG["hosts"][host]["ssh"]
    if host == "r02":
        inner = f"ssh {' '.join(SSH_OPTS)} {target} {shlex.quote(command)}"
        argv = ["ssh", *SSH_OPTS, CFG["hosts"]["r01"]["ssh"], inner]
    else:
        argv = ["ssh", *SSH_OPTS, target, command]
    return run(argv, timeout, check)


def other_host(host):
    return "r02" if host == "r01" else "r01"


def workdir(host):
    return CFG["hosts"][host]["workdir"]


def source_path(size_mib):
    return f"{CFG['source_dir']}/source-{size_mib}mib.bin"


def dest_path(case, receiver, protocol, run_index):
    return f"{workdir(receiver)}/q4-{case['name']}-{protocol}-{run_index}.bin"


def ensure_source(host, size_mib, timeout):
    path = source_path(size_mib)
    seed = f"{CFG['source_dir']}/seed-64mib.bin"
    copies = size_mib // 64
    command = (
        f"mkdir -p {CFG['source_dir']} {workdir(host)}; "
        f"if [ ! -f {path} ] || [ \"$(stat -c %s {path} 2>/dev/null)\" != "
        f"\"{size_mib * 1024 * 1024}\" ]; then "
        f"[ -f {seed} ] || dd if=/dev/urandom of={seed} bs=1M count=64 2>/dev/null; "
        f"rm -f {path}; "
        f"for i in $(seq 1 {copies}); do cat {seed}; done > {path}; "
        f"fi; stat -c %s {path}"
    )
    result = ssh(host, command, timeout=timeout, check=True)
    actual = int(result.stdout.strip())
    expected = size_mib * 1024 * 1024
    if actual != expected:
        raise RuntimeError(f"{host}:{path} has {actual} bytes, expected {expected}")


def record_cc():
    for host in ("r01", "r02"):
        ORIG_CC[host] = ssh(
            host, "sysctl -n net.ipv4.tcp_congestion_control"
        ).stdout.strip()


def restore_cc():
    for host, cc in ORIG_CC.items():
        ssh(
            host,
            f"sysctl -w net.ipv4.tcp_congestion_control={cc} >/dev/null 2>&1; true",
        )


def set_tcp_cc(host, cc):
    available = ssh(
        host, "sysctl -n net.ipv4.tcp_available_congestion_control"
    ).stdout
    if cc not in available.split():
        raise RuntimeError(f"{host} has no {cc}: {available.strip()}")
    ssh(host, f"sysctl -w net.ipv4.tcp_congestion_control={cc} >/dev/null", check=True)


def clear_netem(host):
    ssh(host, f"tc qdisc del dev {CFG['iface']} root 2>/dev/null; true")


def apply_netem(host, case):
    clear_netem(host)
    if (
        not case.get("delay_ms")
        and not case.get("loss_pct")
        and not case.get("rate")
    ):
        return
    if case.get("gemodel"):
        loss = f"loss gemodel {case['gemodel']}"
    else:
        loss = f"loss {case['loss_pct']:g}%"
    netem = f"netem delay {case['delay_ms']}ms {loss} limit 100000"
    if case.get("rate"):
        netem += f" rate {case['rate']}"
    port = CFG["data_port"]
    connections = max(int(case.get("quic_connections", 1)), 1)
    commands = [
        f"tc qdisc add dev {CFG['iface']} root handle 1: prio bands 3",
        f"tc qdisc add dev {CFG['iface']} parent 1:3 handle 30: {netem}",
        f"tc filter add dev {CFG['iface']} parent 1: protocol ip prio 1 "
        f"u32 match ip protocol 6 0xff match ip dport {port} 0xffff flowid 1:3",
    ]
    for offset in range(connections):
        commands.append(
            f"tc filter add dev {CFG['iface']} parent 1: protocol ip prio 1 "
            f"u32 match ip protocol 17 0xff match ip dport {port + offset} 0xffff "
            f"flowid 1:3"
        )
    for command in commands:
        ssh(host, command, timeout=30, check=True)


def qsync_command(case, protocol, src, dst, overwrite=True):
    sender = case["sender"]
    receiver = other_host(sender)
    target = f"{CFG['hosts'][receiver]['ssh']}:{dst}"
    port = CFG["data_port"]
    connections = max(int(case.get("quic_connections", 1)), 1)
    width = 1 if protocol == "tcp" else connections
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
        str(case.get("parallel", CFG["tcp"]["parallel"])),
        "--inflight-chunks",
        str(case.get("inflight", CFG["tcp"]["inflight"])),
        "--chunk-size",
        f"{case.get('chunk_mib', CFG['tcp']['chunk_mib'])}MiB",
        "--protocol",
        protocol,
    ]
    if "quic_connections" in case or "quic_udp_buffer_mib" in case:
        values.extend(
            [
                "--quic-connections",
                str(connections),
                "--quic-udp-buffer",
                f"{int(case.get('quic_udp_buffer_mib', 64))}MiB",
            ]
        )
    if overwrite:
        values.append("--overwrite")
    return " ".join(shlex.quote(value) for value in values)


def timed_wrapper(command):
    proc_name = CFG.get("proc_name", "qsync-d3")
    script = (
        'TIMEFORMAT="real %3R user %3U sys %3S"; '
        'out=$(mktemp); err=$(mktemp); '
        '{ time ' + command + '; } >"$out" 2>"$err" & pid=$!; '
        'peak=0; tmax=0; qmax=0; '
        'while kill -0 "$pid" 2>/dev/null; do '
        f'  for p in $(pgrep -x {proc_name} 2>/dev/null); do '
        '    r=$(awk \'/^VmHWM:/ {print $2}\' /proc/$p/status 2>/dev/null); '
        '    if [ -n "$r" ] && [ "$r" -gt "$peak" ]; then peak=$r; fi; '
        '    t=$(ps -L -o pcpu=,comm= -p "$p" 2>/dev/null | '
        'awk \'$2 ~ /^qsync/ {if ($1 > m) m = $1} END {print m + 0}\'); '
        '    if [ -n "$t" ]; then '
        '      if awk -v a="$t" -v b="$tmax" \'BEGIN {exit !(a > b)}\'; then tmax=$t; fi; '
        '    fi; '
        '    q=$(ps -L -o pcpu=,comm= -p "$p" 2>/dev/null | '
        'awk \'$2 ~ /^qsync-quic/ {if ($1 > m) m = $1} END {print m + 0}\'); '
        '    if [ -n "$q" ]; then '
        '      if awk -v a="$q" -v b="$qmax" \'BEGIN {exit !(a > b)}\'; then qmax=$q; fi; '
        '    fi; '
        '  done; '
        '  sleep 0.5; '
        'done; '
        'wait "$pid"; rc=$?; '
        'echo "D3_RC=$rc"; echo "D3_PEAK_RSS_KIB=$peak"; '
        'echo "D3_THREAD_MAX=$tmax"; echo "D3_QUIC_THREAD_MAX=$qmax"; '
        'cat "$err"; cat "$out"; rm -f "$out" "$err"; exit "$rc"'
    )
    return "bash -c " + shlex.quote(script)


def start_receiver_sampler(receiver, case):
    if not case.get("metrics"):
        return None
    proc_name = CFG.get("proc_name", "qsync-d3")
    payload = base64.b64encode(SAMPLER_SCRIPT.encode()).decode()
    command = (
        f"rm -f {SAMPLER_STOP} {SAMPLER_OUT}; "
        f"echo {payload} | base64 -d > {SAMPLER_SCRIPT_PATH}; "
        f"chmod 755 {SAMPLER_SCRIPT_PATH}; "
        f"nohup {SAMPLER_SCRIPT_PATH} {shlex.quote(proc_name)} {SAMPLER_OUT} "
        f">/tmp/qsync-d3-sampler.log 2>&1 & echo $!"
    )
    result = ssh(receiver, command, timeout=30)
    pid = result.stdout.strip().splitlines()[-1] if result.stdout.strip() else ""
    return {"pid": pid}


def stop_receiver_sampler(receiver, sampler, row):
    if not sampler:
        return
    result = ssh(
        receiver,
        f"touch {SAMPLER_STOP}; sleep 0.4; cat {SAMPLER_OUT} 2>/dev/null; "
        f"rm -f {SAMPLER_STOP}",
        timeout=30,
    )
    values = {}
    for line in result.stdout.splitlines():
        key, _, value = line.partition("=")
        if key and value:
            values[key.strip()] = value.strip()
    try:
        first_ticks = int(values.get("first_ticks", "0"))
        last_ticks = int(values.get("last_ticks", "0"))
        first_ns = int(values.get("first_ns", "0"))
        last_ns = int(values.get("last_ns", "0"))
        hz = int(values.get("hz", "0"))
    except ValueError:
        return
    if first_ticks == 0 or hz <= 0 or last_ns <= first_ns or last_ticks < first_ticks:
        return
    elapsed = (last_ns - first_ns) / 1e9
    row["recv_cpu_pct"] = round((last_ticks - first_ticks) / hz / elapsed * 100.0, 1)
    row["recv_peak_rss_kib"] = int(values.get("peak_rss_kib", "0")) or ""
    row["recv_thread_pcpu_max"] = values.get("thread_pcpu_max", "")
    for field, key in (
        ("udp_in_errors", "udp_in_errors"),
        ("udp_rcvbuf_errors", "udp_rcvbuf_errors"),
        ("udp_sndbuf_errors", "udp_sndbuf_errors"),
    ):
        try:
            start = int(values.get(f"{key}_start", "0"))
            end = int(values.get(f"{key}_end", "0"))
        except ValueError:
            continue
        if end >= start:
            row[field] = end - start


def base_row(case, run_index, protocol):
    sender = case["sender"]
    return {
        "case": case["name"],
        "run": run_index,
        "sender": sender,
        "receiver": other_host(sender),
        "protocol": protocol,
        "quic_connections": int(case.get("quic_connections", 1)),
        "quic_udp_buffer_mib": int(case.get("quic_udp_buffer_mib", 64)),
        "selected": "",
        "server_transport": "",
        "auto_bbr": "",
        "rtt_ms": "",
        "handshake_lost_packets": "",
        "size_mib": case["size_mib"],
        "delay_ms": case["delay_ms"],
        "loss_pct": case["loss_pct"],
        "gemodel": case.get("gemodel", ""),
        "rate": case.get("rate") or "unlimited",
        "tcp_cc": "",
        "rc": 1,
        "wall_s": "",
        "mib_s": "",
        "cpu_user_s": "",
        "cpu_sys_s": "",
        "cpu_pct": "",
        "peak_rss_kib": "",
        "sender_thread_pcpu_max": "",
        "sender_quic_thread_pcpu_max": "",
        "recv_cpu_pct": "",
        "recv_peak_rss_kib": "",
        "recv_thread_pcpu_max": "",
        "udp_in_errors": "",
        "udp_rcvbuf_errors": "",
        "udp_sndbuf_errors": "",
        "size_ok": False,
        "sha_ok": "",
        "note": case.get("note", ""),
    }


def finish_row(row, text, result, case):
    text = ANSI_RE.sub("", text)
    match = RC_RE.search(text)
    row["rc"] = int(match.group(1)) if match else result.returncode
    summary = SUMMARY_RE.search(text)
    if summary:
        row["mib_s"] = round(float(summary.group(3)), 2)
        row["wall_s"] = round(float(summary.group(2)), 3)
    timing = TIMING_RE.search(text)
    if timing:
        wall = float(timing.group(1))
        user = float(timing.group(2))
        sys_ = float(timing.group(3))
        if not row["wall_s"]:
            row["wall_s"] = round(wall, 3)
        row["cpu_user_s"] = round(user, 3)
        row["cpu_sys_s"] = round(sys_, 3)
        row["cpu_pct"] = round((user + sys_) / wall * 100.0, 1) if wall > 0 else ""
    peak = PEAK_RE.search(text)
    if peak:
        row["peak_rss_kib"] = int(peak.group(1))
    thread = THREAD_RE.search(text)
    if thread:
        row["sender_thread_pcpu_max"] = float(thread.group(1))
    quic_thread = QUIC_THREAD_RE.search(text)
    if quic_thread:
        row["sender_quic_thread_pcpu_max"] = float(quic_thread.group(1))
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
    return row


def sha256(host, path, timeout):
    result = ssh(host, f"sha256sum {shlex.quote(path)} 2>/dev/null || true", timeout)
    fields = result.stdout.split()
    return fields[0] if fields else ""


def run_case(case, protocol, run_index, args):
    sender = case["sender"]
    receiver = other_host(sender)
    size_mib = case["size_mib"]
    size_bytes = size_mib * 1024 * 1024
    src = source_path(size_mib)
    dst = dest_path(case, receiver, protocol, run_index)
    row = base_row(case, run_index, protocol)

    ssh(
        receiver,
        f"rm -f {shlex.quote(dst)} {shlex.quote(dst)}.qsync.part "
        f"{shlex.quote(dst)}.qsync.meta",
        timeout=120,
        check=True,
    )
    if protocol == "tcp":
        cc = "bbr" if CFG["hosts"][sender].get("bbr") else "cubic"
        set_tcp_cc(sender, cc)
        row["tcp_cc"] = cc

    apply_netem(sender, case)
    sampler = None
    try:
        sampler = start_receiver_sampler(receiver, case)
        command = timed_wrapper(qsync_command(case, protocol, src, dst))
        result = ssh(sender, command, timeout=case.get("timeout_s", args.timeout))
        text = result.stdout + "\n" + result.stderr
        if result.returncode == 124:
            proc_name = CFG.get("proc_name", "qsync-d3")
            ssh(sender, f"pkill -f '{proc_name} send' 2>/dev/null; true", timeout=15)
        finish_row(row, text, result, case)

        stat = ssh(
            receiver, f"stat -c %s {shlex.quote(dst)} 2>/dev/null || echo 0", timeout=60
        ).stdout.strip()
        row["size_ok"] = stat.isdigit() and int(stat) == size_bytes
        if case.get("verify"):
            key = (sender, size_mib)
            if not SOURCE_HASH.get(key):
                SOURCE_HASH[key] = sha256(sender, src, 300.0)
            source_hash = SOURCE_HASH[key]
            dest_hash = sha256(receiver, dst, 300.0)
            row["sha_ok"] = bool(source_hash) and source_hash == dest_hash
            if not row["sha_ok"]:
                row["note"] = (row["note"] + " sha256 mismatch").strip()
    finally:
        clear_netem(sender)
        if sampler:
            try:
                stop_receiver_sampler(receiver, sampler, row)
            except RuntimeError as error:
                row["note"] = (row["note"] + f" sampler: {error}").strip()

    if not args.keep_outputs:
        ssh(
            receiver,
            f"rm -f {shlex.quote(dst)} {shlex.quote(dst)}.qsync.part "
            f"{shlex.quote(dst)}.qsync.meta",
            timeout=120,
        )
    return row


def write_csv(rows, path):
    with path.open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=FIELDS, extrasaction="ignore")
        writer.writeheader()
        writer.writerows(rows)


def summarize(rows):
    print("\ncase              protocol  selected  median MiB/s    min      max  runs")
    keys = list(dict.fromkeys((row["case"], row["protocol"]) for row in rows))
    for case_name, protocol in keys:
        selected = [row for row in rows if row["case"] == case_name and row["protocol"] == protocol]
        values = [
            float(row["mib_s"])
            for row in selected
            if row["rc"] == 0 and row["mib_s"] != "" and row["size_ok"]
        ]
        choices = sorted({row["selected"] for row in selected if row["selected"]})
        if not values:
            print(f"{case_name:16s} {protocol:8s} {','.join(choices):9s} {'failed':>12s}")
            continue
        print(
            f"{case_name:16s} {protocol:8s} {','.join(choices):9s} "
            f"{statistics.median(values):12.1f} {min(values):8.1f} "
            f"{max(values):8.1f}  {len(values)}"
        )
    print("\nselection details:")
    for row in rows:
        if row["protocol"] == "auto":
            print(
                f"  {row['case']} run {row['run']}: selected={row['selected']} "
                f"server_transport={row['server_transport']} "
                f"auto_bbr={row['auto_bbr']} rtt_ms={row['rtt_ms']} "
                f"lost={row['handshake_lost_packets']} rc={row['rc']}"
            )


def prepare(cases, timeout):
    sizes = sorted({case["size_mib"] for case in cases})
    rmem_max = int(CFG.get("rmem_max_bytes", 33554432))
    for host in ("r01", "r02"):
        ssh(host, f"mkdir -p {workdir(host)}", check=True)
        ssh(
            host,
            f"sysctl -w net.core.rmem_max={rmem_max} "
            f"net.core.wmem_max={rmem_max} >/dev/null",
            check=True,
        )
        result = ssh(host, f"test -x {CFG['qsync_bin']} && echo ok || echo missing")
        if result.stdout.strip() != "ok":
            raise RuntimeError(f"{CFG['qsync_bin']} missing on {host}")
        ssh(host, "command -v tc >/dev/null", check=True)
    record_cc()
    for host in ("r01", "r02"):
        for size_mib in sizes:
            ensure_source(host, size_mib, timeout)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG))
    parser.add_argument(
        "--cases", default="", help="comma-separated name prefixes, e.g. G1,LAN"
    )
    parser.add_argument("--repeat", type=int, default=0)
    parser.add_argument(
        "--protocols", default="", help="comma-separated protocol filter, e.g. tcp"
    )
    parser.add_argument("--timeout", type=float, default=2400.0)
    parser.add_argument("--out", default="")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--skip-prepare", action="store_true")
    parser.add_argument("--keep-outputs", action="store_true")
    args = parser.parse_args()

    global CFG
    with open(args.config) as handle:
        CFG = json.load(handle)

    prefixes = [prefix.strip() for prefix in args.cases.split(",") if prefix.strip()]
    cases = [
        dict(case)
        for case in CFG["cases"]
        if not prefixes or any(case["name"].startswith(p) for p in prefixes)
    ]
    if not cases:
        print("no matching cases", file=sys.stderr)
        return 2
    if args.repeat:
        for case in cases:
            case["repeat"] = args.repeat
    protocols = [p.strip() for p in args.protocols.split(",") if p.strip()]
    if protocols:
        for case in cases:
            case["protocols"] = [p for p in case["protocols"] if p in protocols]

    if args.dry_run:
        for case in cases:
            for protocol in case["protocols"]:
                for run_index in range(1, case["repeat"] + 1):
                    print(
                        f"{case['name']}: sender={case['sender']} "
                        f"size={case['size_mib']}mib delay={case['delay_ms']}ms "
                        f"loss={case['loss_pct']:g}% gemodel={case.get('gemodel', '')!r} "
                        f"rate={case.get('rate')} protocol={protocol} run={run_index}"
                    )
        return 0

    if not args.skip_prepare:
        prepare(cases, args.timeout)
    else:
        record_cc()

    RESULTS.mkdir(parents=True, exist_ok=True)
    out_path = (
        Path(args.out)
        if args.out
        else RESULTS
        / f"results-{datetime.now(timezone.utc).strftime('%Y%m%d-%H%M%S')}.csv"
    )

    rows = []
    try:
        for case in cases:
            for protocol in case["protocols"]:
                for run_index in range(1, case["repeat"] + 1):
                    try:
                        row = run_case(case, protocol, run_index, args)
                    except RuntimeError as error:
                        print(f"{case['name']} {protocol} run {run_index}: {error}")
                        row = base_row(case, run_index, protocol)
                        row["note"] = (row["note"] + f" {error}").strip()
                    rows.append(row)
                    write_csv(rows, out_path)
                    print(
                        f"{row['case']} {row['protocol']} run {row['run']}: "
                        f"{row['selected'] or '-'} {row['mib_s'] or '-'} MiB/s "
                        f"rc={row['rc']} size_ok={row['size_ok']} "
                        f"sha_ok={row['sha_ok']}",
                        flush=True,
                    )
    finally:
        for host in ("r01", "r02"):
            clear_netem(host)
        restore_cc()

    write_csv(rows, out_path)
    print(f"\nwrote {out_path}")
    summarize(rows)
    return 0


if __name__ == "__main__":
    sys.exit(main())
