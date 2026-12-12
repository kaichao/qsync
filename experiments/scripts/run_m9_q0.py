#!/usr/bin/env python3
"""M9 Q0: quinn BBR stack validation on the r01/r02 link.

r01 (UEK 5.4, kernel BBR) is the new-kernel sender; r02 (3.10, no BBR) is the
old-kernel sender targeted by the conditional QUIC path. netem is attached to
the sender's eno5 egress and matched by u32 to both the qsync TCP data port and
the QUIC UDP port, so both transports see the same delay/loss/rate. The dev
machine reaches r02 through r01.

This runner assumes the static-musl `m9-quic` prototype is already installed
at /root/m9/m9-quic on both hosts. It measures transport throughput only; the
Q0 loopback SHA-256 check is run separately.

Typical use:
  python3 -I experiments/scripts/run_m9_q0.py --cases Q0-S2-1g
  python3 -I experiments/scripts/run_m9_q0.py --cases Q0-S2-10g --skip-prepare
"""

from __future__ import annotations

import argparse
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
DEFAULT_CONFIG = ROOT / "experiments" / "configs" / "m9-q0.json"
RESULTS = ROOT / "experiments" / "results" / "m9-q0"

QSYNC_STATS_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
BASH_TIME_RE = re.compile(r"real (\d+\.\d+) user (\d+\.\d+) sys (\d+\.\d+)")

FIELDS = [
    "case",
    "run",
    "sender",
    "receiver",
    "transport",
    "cc",
    "delay_ms",
    "loss_pct",
    "gemodel",
    "rate",
    "size_mib",
    "rc",
    "wall_s",
    "mib_s",
    "cpu_user_s",
    "cpu_sys_s",
    "cpu_pct",
    "q_sent",
    "q_lost",
    "q_retrans",
    "rtt_ms",
    "cwnd",
    "rss_kib",
    "note",
]

CFG: dict = {}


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


def ssh(host, command, timeout=120.0, check=False):
    target = CFG["hosts"][host]["ssh"]
    if host == "r02":
        inner = (
            f"ssh -o BatchMode=yes -o ConnectTimeout=8 {target} "
            f"{shlex.quote(command)}"
        )
        argv = [
            "ssh",
            "-o",
            "BatchMode=yes",
            "-o",
            "ConnectTimeout=8",
            CFG["hosts"]["r01"]["ssh"],
            inner,
        ]
    else:
        argv = ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", target, command]
    return run(argv, timeout, check)


def other_host(host):
    return "r02" if host == "r01" else "r01"


def cleanup_dest(receiver, dst, args):
    if args.keep_outputs:
        return
    ssh(
        receiver,
        f"rm -f {dst} {dst}.qsync.part {dst}.qsync.meta",
        timeout=60,
    )


def source_path(size_mib):
    return f"{CFG.get('source_dir', CFG['workdir'])}/source-{size_mib}mib.bin"


def tcp_dest_path(size_mib):
    return f"{CFG['workdir']}/dest-tcp-{size_mib}mib.bin"


def quic_dest_path(size_mib):
    return f"{CFG['workdir']}/dest-quic-{size_mib}mib.bin"


def ensure_source(host, size_mib, timeout):
    path = source_path(size_mib)
    seed = f"{CFG.get('source_dir', CFG['workdir'])}/seed-64mib.bin"
    copies = size_mib // 64
    command = (
        f"mkdir -p {CFG['workdir']}; "
        f"if [ ! -f {path} ] || [ \"$(stat -c %s {path} 2>/dev/null)\" != "
        f"\"{size_mib * 1024 * 1024}\" ]; then "
        f"[ -f {seed} ] || dd if=/dev/urandom of={seed} bs=1M count=64 2>/dev/null; "
        f"for i in $(seq 1 {copies}); do cat {seed}; done > {path}; "
        f"fi; stat -c %s {path}"
    )
    result = ssh(host, command, timeout=timeout, check=True)
    actual = int(result.stdout.strip())
    expected = size_mib * 1024 * 1024
    if actual != expected:
        raise RuntimeError(f"{host}:{path} has {actual} bytes, expected {expected}")


def prepare(cases, timeout):
    source_dir = CFG.get("source_dir", CFG["workdir"])
    for host in ("r01", "r02"):
        ssh(
            host,
            f"mkdir -p {CFG['workdir']} {source_dir} /root/m9",
            check=True,
        )
        ssh(
            host,
            "sysctl -w net.core.rmem_max=33554432 "
            "net.core.wmem_max=33554432 >/dev/null",
            check=True,
        )
        result = ssh(host, f"test -x {CFG['m9_bin']} && echo ok || echo missing")
        if result.stdout.strip() != "ok":
            raise RuntimeError(f"{CFG['m9_bin']} missing on {host}")
    record_clock_ticks()
    sizes = {case["size_mib"] for case in cases}
    for host in ("r01", "r02"):
        for size_mib in sorted(sizes):
            ensure_source(host, size_mib, timeout)


def record_clock_ticks():
    for host in ("r01", "r02"):
        CFG["clk_tck"][host] = int(ssh(host, "getconf CLK_TCK").stdout.strip())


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
    commands = [
        f"tc qdisc add dev {CFG['iface']} root handle 1: prio bands 3",
        f"tc qdisc add dev {CFG['iface']} parent 1:3 handle 30: {netem}",
        f"tc filter add dev {CFG['iface']} parent 1: protocol ip prio 1 "
        f"u32 match ip dport {CFG['tcp_port']} 0xffff flowid 1:3",
        f"tc filter add dev {CFG['iface']} parent 1: protocol ip prio 1 "
        f"u32 match ip dport {CFG['udp_port']} 0xffff flowid 1:3",
    ]
    for command in commands:
        ssh(host, command, timeout=30, check=True)


def set_tcp_cc(host, cc):
    available = ssh(
        host, "sysctl -n net.ipv4.tcp_available_congestion_control"
    ).stdout
    if cc not in available.split():
        raise RuntimeError(f"{host} has no {cc}: {available.strip()}")
    ssh(host, f"sysctl -w net.ipv4.tcp_congestion_control={cc} >/dev/null", check=True)


def parse_qsync(text):
    match = QSYNC_STATS_RE.search(text)
    if not match:
        return {}
    return {
        "elapsed_s": float(match.group(2)),
        "mib_s": float(match.group(3)),
        "chunks": int(match.group(4)),
        "resumed": int(match.group(5)),
    }


def parse_bash_time(text):
    match = BASH_TIME_RE.search(text)
    if not match:
        return {}
    real = float(match.group(1))
    user = float(match.group(2))
    sys_ = float(match.group(3))
    return {
        "wall_s": real,
        "cpu_user_s": user,
        "cpu_sys_s": sys_,
        "cpu_pct": (user + sys_) / real * 100.0 if real > 0 else 0.0,
    }


def parse_m9_line(text, role):
    prefix = f"m9-quic: role={role} "
    for line in text.splitlines():
        if line.startswith(prefix):
            fields = {}
            for token in line.split()[2:]:
                if "=" in token:
                    key, value = token.split("=", 1)
                    fields[key] = value
            return fields
    return {}


def base_row(case, run_index, sender, receiver, transport):
    cc = transport.split("-", 1)[1] if "-" in transport else ""
    return {
        "case": case["name"],
        "run": run_index,
        "sender": sender,
        "receiver": receiver,
        "transport": transport,
        "cc": cc,
        "delay_ms": case["delay_ms"],
        "loss_pct": case["loss_pct"],
        "gemodel": case.get("gemodel", ""),
        "rate": case.get("rate") or "unlimited",
        "size_mib": case["size_mib"],
        "rc": 1,
        "wall_s": "",
        "mib_s": "",
        "cpu_user_s": "",
        "cpu_sys_s": "",
        "cpu_pct": "",
        "q_sent": "",
        "q_lost": "",
        "q_retrans": "",
        "rtt_ms": "",
        "cwnd": "",
        "rss_kib": "",
        "note": case.get("note", ""),
    }


def finish_row(row, case, sender, receiver, transport, result, text, size_check):
    row["rc"] = result.returncode
    if transport.startswith("tcp"):
        stats = parse_qsync(text)
        timing = parse_bash_time(text)
        if stats:
            row["mib_s"] = round(stats["mib_s"], 2)
        if timing:
            row["wall_s"] = round(timing["wall_s"], 3)
            row["cpu_user_s"] = round(timing["cpu_user_s"], 3)
            row["cpu_sys_s"] = round(timing["cpu_sys_s"], 3)
            row["cpu_pct"] = round(timing["cpu_pct"], 1)
    else:
        client = parse_m9_line(text, "client")
        if client:
            row["wall_s"] = round(float(client.get("wall_s", "nan")), 3)
            row["mib_s"] = round(float(client.get("mib_s", "nan")), 2)
            clk = CFG["clk_tck"][sender]
            user = int(client.get("utime_ticks", "0")) / clk
            sys_ = int(client.get("stime_ticks", "0")) / clk
            row["cpu_user_s"] = round(user, 3)
            row["cpu_sys_s"] = round(sys_, 3)
            wall = float(client.get("wall_s", "0") or 0)
            row["cpu_pct"] = round((user + sys_) / wall * 100.0, 1) if wall > 0 else ""
            row["q_sent"] = client.get("sent_packets", "")
            row["q_lost"] = client.get("lost_packets", "")
            row["q_retrans"] = ""
            row["rtt_ms"] = client.get("rtt_ms", "")
            row["cwnd"] = client.get("cwnd", "")
            row["rss_kib"] = client.get("rss_kib", "")
    if size_check is not None:
        row["rc"] = row["rc"] if size_check else 1
    return row


def run_tcp(case, transport, run_index, args):
    cc = transport.split("-", 1)[1]
    sender = case["sender"]
    receiver = other_host(sender)
    size_mib = case["size_mib"]
    src = source_path(size_mib)
    dst = tcp_dest_path(size_mib)
    target = f"{CFG['hosts'][receiver]['ssh']}:{dst}"

    set_tcp_cc(sender, cc)
    ssh(receiver, f"rm -f {dst} {dst}.qsync.part {dst}.qsync.meta", check=True)

    command = (
        "bash -c 'TIMEFORMAT=\"real %3R user %3U sys %3S\"; time "
        f"{CFG['qsync_bin']} send {src} {target} "
        f"--remote-bin {CFG['qsync_bin']} "
        f"--port-range {CFG['tcp_port']}-{CFG['tcp_port']} "
        f"--parallel {CFG['tcp']['parallel']} "
        f"--inflight-chunks {CFG['tcp']['inflight']} "
        f"--chunk-size {CFG['tcp']['chunk_mib']}MiB --overwrite'"
    )
    started = time.monotonic()
    result = ssh(sender, command, timeout=args.timeout)
    wall = time.monotonic() - started
    if result.returncode == 124:
        ssh(sender, "pkill -f 'qsync send' 2>/dev/null; true", timeout=15)
    text = result.stdout + result.stderr
    stat = ssh(receiver, f"stat -c %s {dst} 2>/dev/null || echo 0").stdout.strip()
    size_check = stat.isdigit() and int(stat) == size_mib * 1024 * 1024
    row = base_row(case, run_index, sender, receiver, transport)
    finish_row(row, case, sender, receiver, transport, result, text, size_check)
    if row["wall_s"] == "":
        row["wall_s"] = round(wall, 3)
    if row["mib_s"] == "" and wall > 0:
        row["mib_s"] = round(size_mib / wall, 2)
    cleanup_dest(receiver, dst, args)
    return row


def run_quic(case, transport, run_index, args):
    cc = transport.split("-", 1)[1]
    sender = case["sender"]
    receiver = other_host(sender)
    receiver_ip = CFG["hosts"][receiver]["ip"]
    size_mib = case["size_mib"]
    size_bytes = size_mib * 1024 * 1024
    src = source_path(size_mib)
    dst = quic_dest_path(size_mib)
    log = f"{CFG['workdir']}/server-{case['name']}-{transport}-{run_index}.log"
    pid = f"{CFG['workdir']}/server.pid"

    start = (
        f"rm -f {dst} {log} {pid}; "
        f"nohup {CFG['m9_bin']} server --listen 0.0.0.0:{CFG['udp_port']} "
        f"--expect-bytes {size_bytes} --output {dst} "
        f"--streams {CFG['quic']['streams']} --cc {cc} "
        f"> {log} 2>&1 & echo $! > {pid}"
    )
    ssh(receiver, start, timeout=60, check=True)
    time.sleep(1.0)

    command = (
        "bash -c 'TIMEFORMAT=\"real %3R user %3U sys %3S\"; time "
        f"{CFG['m9_bin']} client --connect {receiver_ip}:{CFG['udp_port']} "
        f"--source {src} --streams {CFG['quic']['streams']} --cc {cc}'"
    )
    started = time.monotonic()
    result = ssh(sender, command, timeout=args.timeout)
    wall = time.monotonic() - started
    if result.returncode == 124:
        ssh(sender, "pkill -f 'm9-quic client' 2>/dev/null; true", timeout=15)

    server_text = ""
    for _ in range(20):
        server_text = ssh(receiver, f"cat {log} 2>/dev/null || true").stdout
        if "role=server" in server_text:
            break
        time.sleep(0.5)
    ssh(receiver, f"kill $(cat {pid}) 2>/dev/null; true", timeout=15)

    text = result.stdout + result.stderr
    server = parse_m9_line(server_text, "server")
    size_check = server.get("bytes", "") == str(size_bytes)
    row = base_row(case, run_index, sender, receiver, transport)
    finish_row(row, case, sender, receiver, transport, result, text, size_check)
    if row["wall_s"] == "":
        row["wall_s"] = round(wall, 3)
    cleanup_dest(receiver, dst, args)
    return row


def run_case(case, transport, run_index, args):
    sender = case["sender"]
    apply_netem(sender, case)
    if transport.startswith("tcp"):
        return run_tcp(case, transport, run_index, args)
    return run_quic(case, transport, run_index, args)


def summarize(rows):
    print("\ncase                transport   median MiB/s    min      max  runs")
    keys = list(dict.fromkeys((row["case"], row["transport"]) for row in rows))
    for case_name, transport in keys:
        values = [
            float(row["mib_s"])
            for row in rows
            if row["case"] == case_name
            and row["transport"] == transport
            and row["rc"] == 0
            and row["mib_s"] != ""
        ]
        if not values:
            print(f"{case_name:18s} {transport:11s} {'failed':>12s}")
            continue
        print(
            f"{case_name:18s} {transport:11s} {statistics.median(values):12.1f} "
            f"{min(values):8.1f} {max(values):8.1f}  {len(values)}"
        )


def check_udp(args):
    case = {
        "name": "udp-check",
        "delay_ms": 100,
        "loss_pct": 0.1,
        "rate": "1gbit",
        "gemodel": "",
    }
    for host in ("r01", "r02"):
        result = ssh(host, "command -v iperf3 || echo missing")
        if result.stdout.strip() == "missing":
            raise RuntimeError(f"iperf3 missing on {host}")
    apply_netem("r01", case)
    try:
        ssh(
            "r02",
            "pkill -f 'iperf3 -s' 2>/dev/null; "
            "nohup iperf3 -s -p 4433 > /dev/shm/m9/iperf.log 2>&1 & "
            "echo $! > /dev/shm/m9/iperf.pid",
            timeout=30,
            check=True,
        )
        time.sleep(1.0)
        result = ssh(
            "r01",
            "iperf3 -u -c 10.255.11.2 -p 4433 -b 2G -t 5 -J",
            timeout=60,
        )
        if result.returncode != 0:
            raise RuntimeError(result.stderr[-1000:])
        payload = json.loads(result.stdout)
        summary = payload["end"]["sum"]
        print(
            "udp check: "
            f"offered={summary['bits_per_second'] / 1e9:.2f} Gbps "
            f"lost={summary['lost_percent']:.2f}% "
            f"jitter={summary['jitter_ms']:.2f} ms (expect ~50% loss at 2G offered)"
        )
    finally:
        ssh("r02", "kill $(cat /dev/shm/m9/iperf.pid) 2>/dev/null; true")
        clear_netem("r01")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG))
    parser.add_argument(
        "--cases", default="", help="comma-separated name prefixes, e.g. S0,S2"
    )
    parser.add_argument("--repeat", type=int, default=0)
    parser.add_argument("--size-mib", type=int, default=0)
    parser.add_argument("--timeout", type=float, default=1200.0)
    parser.add_argument("--out", default="")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--skip-prepare", action="store_true")
    parser.add_argument("--keep-outputs", action="store_true")
    parser.add_argument("--check-udp", action="store_true")
    args = parser.parse_args()

    global CFG
    with open(args.config) as handle:
        CFG = json.load(handle)
    CFG["clk_tck"] = {}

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
    if args.size_mib:
        for case in cases:
            case["size_mib"] = args.size_mib
            if args.size_mib < 1024:
                case["repeat"] = max(1, case["repeat"])
            if args.size_mib % 64 != 0:
                print("--size-mib must be a multiple of 64", file=sys.stderr)
                return 2

    if args.dry_run:
        for case in cases:
            for transport in case["transports"]:
                print(
                    f"{case['name']}: sender={case['sender']} "
                    f"size={case['size_mib']}mib delay={case['delay_ms']}ms "
                    f"loss={case['loss_pct']:g}% rate={case.get('rate')} "
                    f"transport={transport} repeat={case['repeat']}"
                )
        return 0

    if args.check_udp:
        check_udp(args)
        return 0

    if not args.skip_prepare:
        prepare(cases, args.timeout)
    else:
        record_clock_ticks()

    RESULTS.mkdir(parents=True, exist_ok=True)
    out_path = (
        Path(args.out)
        if args.out
        else RESULTS
        / f"results-{datetime.now(timezone.utc).strftime('%Y%m%d-%H%M%S')}.csv"
    )

    rows = []
    shaped = set()
    try:
        for case in cases:
            for transport in case["transports"]:
                for run_index in range(1, case["repeat"] + 1):
                    try:
                        row = run_case(case, transport, run_index, args)
                    except RuntimeError as error:
                        print(f"{case['name']} {transport} run {run_index}: {error}")
                        row = base_row(
                            case,
                            run_index,
                            case["sender"],
                            other_host(case["sender"]),
                            transport,
                        )
                    rows.append(row)
                    shaped.add(case["sender"])
                    print(
                        f"{row['case']} {row['transport']} run {row['run']}: "
                        f"{row['mib_s'] or '-'} MiB/s rc={row['rc']}",
                        flush=True,
                    )
    finally:
        for host in shaped:
            clear_netem(host)
        ssh("r01", "sysctl -w net.ipv4.tcp_congestion_control=bbr >/dev/null 2>&1; true")
        ssh("r02", "sysctl -w net.ipv4.tcp_congestion_control=cubic >/dev/null 2>&1; true")

    with out_path.open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=FIELDS)
        writer.writeheader()
        writer.writerows(rows)
    print(f"\nwrote {out_path}")
    summarize(rows)
    return 0


if __name__ == "__main__":
    sys.exit(main())
