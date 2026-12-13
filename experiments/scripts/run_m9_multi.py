#!/usr/bin/env python3
"""M9 D1: multi-connection QUIC prototype on the r01/r02 10GE link.

The static-musl `m9-multi` prototype is expected at CFG["m9_bin"] on both
hosts. Each case runs N independent connections for a fixed total stream
count. WAN cases apply netem on the sender's egress and match the UDP port
range; LAN cases run without netem.

Typical use:
  python3 -I experiments/scripts/run_m9_multi.py --cases D1-LAN
  python3 -I experiments/scripts/run_m9_multi.py --cases D1-WAN --dry-run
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
DEFAULT_CONFIG = ROOT / "experiments" / "configs" / "m9-multi.json"
RESULTS = ROOT / "experiments" / "results" / "m9-multi"

HASH_RE = re.compile(r"\b([0-9a-f]{64})\b")
FIELDS = [
    "case",
    "run",
    "connections",
    "streams",
    "udp_buffer_mib",
    "sender",
    "receiver",
    "size_mib",
    "delay_ms",
    "loss_pct",
    "rate",
    "rc",
    "wall_s",
    "mib_s",
    "sha_ok",
    "client_cores",
    "server_cores",
    "client_max_conn_pct",
    "server_max_conn_pct",
    "client_rss_kib",
    "server_rss_kib",
    "rtt_ms",
    "lost_packets",
    "sent_packets",
    "conn_min_mib",
    "conn_max_mib",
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


def source_path(size_mib):
    return f"{CFG.get('source_dir', CFG['workdir'])}/source-{size_mib}mib.bin"


def dest_path(case, connections, run_index):
    return f"{CFG['workdir']}/dest-{case['name']}-n{connections}-r{run_index}.bin"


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
    for host in ("r01", "r02"):
        ssh(
            host,
            f"mkdir -p {CFG['workdir']} {CFG.get('source_dir', CFG['workdir'])} "
            "/root/m9",
            check=True,
        )
        ssh(
            host,
            "sysctl -w net.core.rmem_max=268435456 "
            "net.core.wmem_max=268435456 >/dev/null",
            check=True,
        )
        result = ssh(host, f"test -x {CFG['m9_bin']} && echo ok || echo missing")
        if result.stdout.strip() != "ok":
            raise RuntimeError(f"{CFG['m9_bin']} missing on {host}")
    record_clock_ticks()
    for case in cases:
        ensure_source(case["sender"], case["size_mib"], timeout)


def record_clock_ticks():
    for host in ("r01", "r02"):
        CFG.setdefault("clk_tck", {})[host] = int(
            ssh(host, "getconf CLK_TCK").stdout.strip()
        )


def clear_netem(host):
    ssh(host, f"tc qdisc del dev {CFG['iface']} root 2>/dev/null; true")


def apply_netem(host, case, max_connections):
    clear_netem(host)
    if (
        not case.get("delay_ms")
        and not case.get("loss_pct")
        and not case.get("rate")
    ):
        return
    loss = f"loss {case['loss_pct']:g}%"
    netem = f"netem delay {case['delay_ms']}ms {loss} limit 100000"
    if case.get("rate"):
        netem += f" rate {case['rate']}"
    commands = [
        f"tc qdisc add dev {CFG['iface']} root handle 1: prio bands 3",
        f"tc qdisc add dev {CFG['iface']} parent 1:3 handle 30: {netem}",
    ]
    for offset in range(max_connections):
        port = CFG["udp_port"] + offset
        commands.append(
            f"tc filter add dev {CFG['iface']} parent 1: protocol ip prio 1 "
            f"u32 match ip dport {port} 0xffff flowid 1:3"
        )
    for command in commands:
        ssh(host, command, timeout=30, check=True)


def parse_fields(line):
    fields = {}
    for token in line.split():
        if "=" in token:
            key, value = token.split("=", 1)
            fields[key] = value
    return fields


def parse_role_line(text, role, aggregate):
    for line in text.splitlines():
        if not line.startswith(f"m9-multi: role={role} "):
            continue
        fields = parse_fields(line)
        if aggregate and "connections" in fields:
            return fields
        if not aggregate and "conn" in fields:
            return fields
    return {}


def parse_conn_lines(text, role):
    conns = []
    for line in text.splitlines():
        if not line.startswith(f"m9-multi: role={role} "):
            continue
        fields = parse_fields(line)
        if "conn" in fields:
            conns.append(fields)
    return conns


def sha256(host, path, timeout=120.0):
    result = ssh(host, f"sha256sum {path}", timeout=timeout)
    match = HASH_RE.search(result.stdout)
    return match.group(1) if match else ""


def run_one(case, connections, run_index, args):
    sender = case["sender"]
    receiver = other_host(sender)
    receiver_ip = CFG["hosts"][receiver]["ip"]
    size_mib = case["size_mib"]
    size_bytes = size_mib * 1024 * 1024
    streams = case.get("streams", CFG["streams"])
    buffer_mib = case.get("udp_buffer_mib", CFG["udp_buffer_mib"])
    src = source_path(size_mib)
    dst = dest_path(case, connections, run_index)
    log = f"{CFG['workdir']}/server-{case['name']}-n{connections}-r{run_index}.log"
    pid = f"{CFG['workdir']}/server-multi.pid"

    start = (
        f"rm -f {dst} {log} {pid}; "
        f"nohup {CFG['m9_bin']} server --listen 0.0.0.0:{CFG['udp_port']} "
        f"--expect-bytes {size_bytes} --output {dst} "
        f"--connections {connections} --streams {streams} --cc bbr "
        f"--udp-buffer-mib {buffer_mib} "
        f"> {log} 2>&1 & echo $! > {pid}"
    )
    ssh(receiver, start, timeout=60, check=True)
    time.sleep(1.0)

    command = (
        "bash -c 'TIMEFORMAT=\"real %3R user %3U sys %3S\"; time "
        f"{CFG['m9_bin']} client --connect {receiver_ip}:{CFG['udp_port']} "
        f"--source {src} --connections {connections} --streams {streams} "
        f"--cc bbr --udp-buffer-mib {buffer_mib}'"
    )
    started = time.monotonic()
    result = ssh(sender, command, timeout=args.timeout)
    wall = time.monotonic() - started
    if result.returncode == 124:
        ssh(sender, "pkill -f 'm9-multi client' 2>/dev/null; true", timeout=15)

    server_text = ""
    for _ in range(20):
        server_text = ssh(receiver, f"cat {log} 2>/dev/null || true").stdout
        if f"role=server connections={connections}" in server_text:
            break
        time.sleep(0.5)
    ssh(receiver, f"kill $(cat {pid}) 2>/dev/null; true", timeout=15)

    text = result.stdout + result.stderr
    client = parse_role_line(text, "client", aggregate=True)
    server = parse_role_line(server_text, "server", aggregate=True)
    client_conns = parse_conn_lines(text, "client")
    server_conns = parse_conn_lines(server_text, "server")

    sha_ok = ""
    if result.returncode == 0 and server.get("bytes") == str(size_bytes):
        src_hash = sha256(sender, src)
        dst_hash = sha256(receiver, dst)
        sha_ok = str(bool(src_hash) and src_hash == dst_hash)

    def fnum(fields, key, default=""):
        try:
            return float(fields[key])
        except (KeyError, TypeError, ValueError):
            return default

    client_ticks = fnum(client, "process_utime_ticks", 0) + fnum(
        client, "process_stime_ticks", 0
    )
    server_ticks = fnum(server, "process_utime_ticks", 0) + fnum(
        server, "process_stime_ticks", 0
    )
    client_wall = fnum(client, "wall_s", wall)
    server_wall = fnum(server, "wall_s", wall)
    clk_tck = CFG["clk_tck"][sender]
    server_clk = CFG["clk_tck"][receiver]
    client_cores = client_ticks / clk_tck / client_wall if client_wall else ""
    server_cores = server_ticks / server_clk / server_wall if server_wall else ""

    def max_conn_pct(conns, wall_s):
        values = []
        for conn in conns:
            try:
                values.append(float(conn["cpu_ms"]) / 1000.0 / wall_s * 100.0)
            except (KeyError, ValueError, ZeroDivisionError):
                pass
        return max(values) if values else ""

    def conn_mib(conns):
        values = []
        for conn in conns:
            try:
                values.append(float(conn["mib_s"]))
            except (KeyError, ValueError):
                pass
        return (min(values), max(values)) if values else ("", "")

    cmin, cmax = conn_mib(client_conns)
    smin, smax = conn_mib(server_conns)
    lost = sum(
        int(conn.get("lost_packets", 0))
        for conn in client_conns
        if conn.get("lost_packets", "").isdigit()
    )
    sent = sum(
        int(conn.get("sent_packets", 0))
        for conn in client_conns
        if conn.get("sent_packets", "").isdigit()
    )
    rtt = fnum(client_conns[0], "rtt_ms", "") if client_conns else ""

    row = {
        "case": case["name"],
        "run": run_index,
        "connections": connections,
        "streams": streams,
        "udp_buffer_mib": buffer_mib,
        "sender": sender,
        "receiver": receiver,
        "size_mib": size_mib,
        "delay_ms": case.get("delay_ms", 0),
        "loss_pct": case.get("loss_pct", 0),
        "rate": case.get("rate") or "unlimited",
        "rc": result.returncode,
        "wall_s": round(fnum(client, "wall_s", wall), 3),
        "mib_s": round(fnum(client, "mib_s", 0), 2),
        "sha_ok": sha_ok,
        "client_cores": round(client_cores, 2) if client_cores != "" else "",
        "server_cores": round(server_cores, 2) if server_cores != "" else "",
        "client_max_conn_pct": round(max_conn_pct(client_conns, client_wall), 1)
        if client_conns
        else "",
        "server_max_conn_pct": round(max_conn_pct(server_conns, server_wall), 1)
        if server_conns
        else "",
        "client_rss_kib": client.get("rss_kib", ""),
        "server_rss_kib": server.get("rss_kib", ""),
        "rtt_ms": round(rtt, 3) if rtt != "" else "",
        "lost_packets": lost,
        "sent_packets": sent,
        "conn_min_mib": cmin,
        "conn_max_mib": cmax,
        "note": case.get("note", ""),
    }
    if not args.keep_outputs:
        ssh(receiver, f"rm -f {dst} {log} {pid}", timeout=30)
    return row


def summarize(rows):
    print("\ncase                  N   median MiB/s     min      max  runs")
    keys = list(
        dict.fromkeys((row["case"], row["connections"]) for row in rows)
    )
    for case_name, connections in keys:
        values = [
            float(row["mib_s"])
            for row in rows
            if row["case"] == case_name
            and row["connections"] == connections
            and row["rc"] == 0
            and row["mib_s"] != ""
        ]
        if not values:
            print(f"{case_name:20s} {connections:2d} {'failed':>12s}")
            continue
        print(
            f"{case_name:20s} {connections:2d} {statistics.median(values):12.1f} "
            f"{min(values):8.1f} {max(values):8.1f}  {len(values)}"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG))
    parser.add_argument("--cases", default="", help="comma-separated name prefixes")
    parser.add_argument(
        "--exact",
        action="store_true",
        help="match --cases names exactly instead of by prefix",
    )
    parser.add_argument("--repeat", type=int, default=0)
    parser.add_argument("--size-mib", type=int, default=0)
    parser.add_argument("--timeout", type=float, default=1800.0)
    parser.add_argument("--out", default="")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--skip-prepare", action="store_true")
    parser.add_argument("--keep-outputs", action="store_true")
    args = parser.parse_args()

    global CFG
    with open(args.config) as handle:
        CFG = json.load(handle)
    CFG["clk_tck"] = {}

    prefixes = [prefix.strip() for prefix in args.cases.split(",") if prefix.strip()]

    def selected(case):
        if not prefixes:
            return True
        if args.exact:
            return case["name"] in prefixes
        return any(case["name"].startswith(p) for p in prefixes)

    cases = [dict(case) for case in CFG["cases"] if selected(case)]
    if not cases:
        print("no matching cases", file=sys.stderr)
        return 2
    if args.repeat:
        for case in cases:
            case["repeat"] = args.repeat
    if args.size_mib:
        for case in cases:
            case["size_mib"] = args.size_mib
            if args.size_mib % 64 != 0:
                print("--size-mib must be a multiple of 64", file=sys.stderr)
                return 2

    if args.dry_run:
        for case in cases:
            for connections in case["connections"]:
                print(
                    f"{case['name']}: sender={case['sender']} "
                    f"size={case['size_mib']}mib N={connections} "
                    f"delay={case['delay_ms']}ms loss={case['loss_pct']:g}% "
                    f"rate={case.get('rate')} repeat={case['repeat']}"
                )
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
    try:
        for case in cases:
            max_connections = max(case["connections"])
            apply_netem(case["sender"], case, max_connections)
            for run_index in range(1, case["repeat"] + 1):
                for connections in case["connections"]:
                    print(
                        f"{case['name']} N={connections} run={run_index}",
                        flush=True,
                    )
                    rows.append(run_one(case, connections, run_index, args))
            clear_netem(case["sender"])
    finally:
        for host in ("r01", "r02"):
            try:
                clear_netem(host)
            except Exception:
                pass

    with open(out_path, "w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=FIELDS)
        writer.writeheader()
        writer.writerows(rows)
    print(f"\nwrote {out_path}")
    summarize(rows)
    return 0 if all(row["rc"] == 0 for row in rows) else 1


if __name__ == "__main__":
    sys.exit(main())
