#!/usr/bin/env python3
"""M7 WAN baseline: qsync throughput under emulated delay, loss, and rate cap.

r01 (10.255.11.1) sends to r02 (10.255.11.2) over a direct 10GE link. netem is
attached to r01's eno5 egress and matched by u32 to the qsync data port only,
so the SSH control plane is not shaped. The receiver writes to /dev/shm to
keep disks out of the measurement. Traffic is one-way; delay on r01 egress
adds roughly the same amount to TCP RTT.

Both hosts run CentOS 7 kernel 3.10, which only provides cubic/reno, so every
case uses CUBIC. BBR needs a newer sender kernel and is out of scope here.
"""

from __future__ import annotations

import argparse
import csv
import re
import statistics
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
RESULTS = ROOT / "experiments" / "results" / "m7-wan"

R01 = "root@r01"
R02 = "root@r02"
IFACE = "eno5"
PORT = 41000
QSEND = "/root/qsync-release-verify/qsync"
QREMOTE = "/root/qsync-release-verify/qsync"
SEED = "/root/qsync-v010/source-1g.bin"


def source_path(size_mib):
    return f"/dev/shm/wan/source-{size_mib}mib.bin"


def destination_path(size_mib):
    return f"/dev/shm/wan/dest-{size_mib}mib.bin"

QSYNC_STATS_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
BASH_TIME_RE = re.compile(r"real (\d+\.\d+) user (\d+\.\d+) sys (\d+\.\d+)")

FIELDS = [
    "name",
    "cc",
    "size_mib",
    "chunk_mib",
    "delay_ms",
    "loss_pct",
    "loss_corr",
    "rate",
    "parallel",
    "inflight",
    "run",
    "rc",
    "wall_s",
    "qsync_elapsed_s",
    "qsync_mib_s",
    "mib_s",
    "cpu_pct",
    "chunks",
    "resumed",
    "note",
]


def case(
    name,
    delay_ms,
    loss_pct,
    rate,
    parallel,
    inflight,
    note="",
    loss_corr=0.0,
    gemodel=None,
):
    return {
        "name": name,
        "delay_ms": delay_ms,
        "loss_pct": loss_pct,
        "loss_corr": loss_corr,
        "gemodel": gemodel,
        "rate": rate,
        "parallel": parallel,
        "inflight": inflight,
        "note": note,
    }


CASES = [
    case("S0-baseline", 0, 0.0, None, 8, 2, "10GE, no netem"),
    *[
        case(f"S1-d{delay}", delay, 0.0, "1gbit", 8, 2)
        for delay in (0, 25, 50, 100, 200)
    ],
    *[
        case(f"S2-l{loss:g}", 100, loss, "1gbit", 8, 2)
        for loss in (0.01, 0.1, 1.0)
    ],
    *[
        case(f"S3-p{parallel}", 100, 0.1, "1gbit", parallel, 2)
        for parallel in (8, 16, 32)
    ],
    *[
        case(f"S4-i{inflight}", 200, 0.1, "1gbit", 16, inflight)
        for inflight in (2, 4, 8)
    ],
    *[
        case(f"S5-p{parallel}", 100, 0.1, "1gbit", parallel, 2)
        for parallel in (1, 2, 4)
    ],
    case(
        "S6-burst",
        100,
        1.0,
        "1gbit",
        8,
        2,
        "loss gemodel 1% 25% 100% 0%",
        loss_corr=25.0,
        gemodel="1% 25% 100% 0%",
    ),
]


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


def ssh(command, timeout=120.0, check=False):
    return run(
        ["ssh", "-o", "BatchMode=yes", "-o", "ConnectTimeout=8", R01, command],
        timeout,
        check,
    )


def prepare(size_mib):
    src = source_path(size_mib)
    copies = size_mib // 1024
    build = f"for i in $(seq 1 {copies}); do cat {SEED}; done > {src}"
    ssh(
        f"mkdir -p /dev/shm/wan && [ -f {src} ] || ( {build} )",
        timeout=600,
        check=True,
    )
    ssh(
        f"ssh -o BatchMode=yes {R02} 'mkdir -p /dev/shm/wan'",
        timeout=30,
        check=True,
    )


def set_cc(cc):
    result = ssh(
        f"sysctl -w net.ipv4.tcp_congestion_control={cc}", timeout=30
    )
    if result.returncode != 0:
        raise RuntimeError(
            f"failed to set congestion control to {cc}: {result.stderr[-500:]}"
        )


def clear_netem():
    ssh(f"tc qdisc del dev {IFACE} root 2>/dev/null; true", timeout=30)


def apply_netem(case):
    clear_netem()
    if case["rate"] is None and case["delay_ms"] == 0 and case["loss_pct"] == 0:
        return
    if case.get("gemodel"):
        loss = f"loss gemodel {case['gemodel']}"
    else:
        loss = f"loss {case['loss_pct']:g}%"
        if case.get("loss_corr"):
            loss += f" {case['loss_corr']:g}%"
    netem = f"netem delay {case['delay_ms']}ms {loss} limit 100000"
    if case["rate"]:
        netem += f" rate {case['rate']}"
    ssh(
        f"tc qdisc add dev {IFACE} root handle 1: prio bands 3",
        timeout=30,
        check=True,
    )
    ssh(
        f"tc qdisc add dev {IFACE} parent 1:3 handle 30: {netem}",
        timeout=30,
        check=True,
    )
    ssh(
        f"tc filter add dev {IFACE} parent 1: protocol ip prio 1 "
        f"u32 match ip dport {PORT} 0xffff flowid 1:3",
        timeout=30,
        check=True,
    )


def parse_qsync(text):
    match = QSYNC_STATS_RE.search(text)
    if not match:
        return {}
    return {
        "qsync_elapsed_s": float(match.group(2)),
        "qsync_mib_s": float(match.group(3)),
        "chunks": int(match.group(4)),
        "resumed": int(match.group(5)),
    }


def parse_bash_time(text):
    match = BASH_TIME_RE.search(text)
    if not match:
        return {}
    real = float(match.group(1))
    user = float(match.group(2))
    sys = float(match.group(3))
    return {
        "bash_real_s": real,
        "bash_user_s": user,
        "bash_sys_s": sys,
        "cpu_pct": (user + sys) / real * 100.0 if real > 0 else 0.0,
    }


def run_case(case, run_index, timeout, cc, size_mib, chunk_mib):
    src = source_path(size_mib)
    dst = destination_path(size_mib)
    apply_netem(case)
    ssh(
        f"ssh -o BatchMode=yes {R02} "
        f"'rm -f {dst} {dst}.qsync.part {dst}.qsync.meta'",
        timeout=30,
        check=True,
    )
    ssh(
        "rm -f /tmp/m7-ss.log; "
        f"( for i in $(seq 1 {int(timeout)}); do date +%s; "
        f"ss -tin state established 2>/dev/null | grep -A1 ':{PORT} '; "
        "sleep 1; done ) > /tmp/m7-ss.log 2>&1 & echo $! > /tmp/m7-ss.pid",
        timeout=30,
        check=True,
    )
    command = (
        "bash -c 'TIMEFORMAT=\"real %3R user %3U sys %3S\"; "
        f"time {QSEND} send {src} {R02}:{dst} "
        f"--remote-bin {QREMOTE} --port-range {PORT}-{PORT} "
        f"--parallel {case['parallel']} --inflight-chunks {case['inflight']} "
        f"--chunk-size {chunk_mib}MiB "
        "--overwrite'"
    )
    started = time.monotonic()
    result = ssh(command, timeout=timeout)
    wall = time.monotonic() - started
    if result.returncode == 124:
        ssh("pkill -f 'qsync send' 2>/dev/null; true", timeout=15)
    ssh("kill $(cat /tmp/m7-ss.pid) 2>/dev/null; true", timeout=15)

    ss_log = ssh("cat /tmp/m7-ss.log 2>/dev/null || true", timeout=30).stdout
    log_text = result.stdout + result.stderr
    log_dir = (
        RESULTS
        / cc
        / f"{size_mib}mib"
        / f"chunk-{chunk_mib}mib"
        / case["name"]
        / f"run-{run_index}"
    )
    log_dir.mkdir(parents=True, exist_ok=True)
    (log_dir / "qsync.log").write_text(log_text)
    (log_dir / "ss.log").write_text(ss_log)

    qsync = parse_qsync(log_text)
    bash_time = parse_bash_time(log_text)
    mib_s = qsync.get("qsync_mib_s")
    if mib_s is None and wall > 0:
        mib_s = size_mib / wall

    return {
        "name": case["name"],
        "cc": cc,
        "size_mib": size_mib,
        "chunk_mib": chunk_mib,
        "delay_ms": case["delay_ms"],
        "loss_pct": case["loss_pct"],
        "loss_corr": case.get("loss_corr", 0.0),
        "rate": case["rate"] or "unlimited",
        "parallel": case["parallel"],
        "inflight": case["inflight"],
        "run": run_index,
        "rc": result.returncode,
        "wall_s": round(wall, 3),
        "qsync_elapsed_s": qsync.get("qsync_elapsed_s", ""),
        "qsync_mib_s": qsync.get("qsync_mib_s", ""),
        "mib_s": round(mib_s, 2) if mib_s is not None else "",
        "cpu_pct": round(bash_time.get("cpu_pct", 0.0), 1),
        "chunks": qsync.get("chunks", ""),
        "resumed": qsync.get("resumed", ""),
        "note": case["note"],
    }


def summarize(rows):
    print("\ncase                 median MiB/s   min     max   runs")
    for name in dict.fromkeys(row["name"] for row in rows):
        values = [
            row["mib_s"]
            for row in rows
            if row["name"] == name and row["rc"] == 0 and row["mib_s"] != ""
        ]
        if not values:
            print(f"{name:20s} {'failed':>12s}")
            continue
        print(
            f"{name:20s} {statistics.median(values):12.1f} "
            f"{min(values):7.1f} {max(values):7.1f}   {len(values)}"
        )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--cases", default="", help="comma-separated name prefixes, e.g. S1,S3"
    )
    parser.add_argument("--repeat", type=int, default=2)
    parser.add_argument("--timeout", type=float, default=900.0)
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--skip-prepare", action="store_true")
    parser.add_argument("--cc", default="cubic", choices=["cubic", "bbr"])
    parser.add_argument("--keep-cc", action="store_true")
    parser.add_argument("--size-mib", type=int, default=1024)
    parser.add_argument("--chunk-mib", type=int, default=16)
    parser.add_argument(
        "--no-append", dest="append", action="store_false", default=True
    )
    args = parser.parse_args()

    if args.size_mib < 1024 or args.size_mib % 1024 != 0:
        print(
            "--size-mib must be a multiple of 1024 and at least 1024",
            file=sys.stderr,
        )
        return 2
    if args.chunk_mib < 4 or args.chunk_mib > 64:
        print("--chunk-mib must be between 4 and 64", file=sys.stderr)
        return 2

    prefixes = [prefix.strip() for prefix in args.cases.split(",") if prefix.strip()]
    selected = [
        item
        for item in CASES
        if not prefixes or any(item["name"].startswith(p) for p in prefixes)
    ]
    if not selected:
        print("no matching cases", file=sys.stderr)
        return 2

    if args.dry_run:
        for item in selected:
            print(
                f"{item['name']}: cc={args.cc} size={args.size_mib}mib "
                f"chunk={args.chunk_mib}mib delay={item['delay_ms']}ms "
                f"loss={item['loss_pct']:g}% corr={item.get('loss_corr', 0):g}% "
                f"rate={item['rate']} "
                f"parallel={item['parallel']} inflight={item['inflight']}"
            )
        return 0

    RESULTS.mkdir(parents=True, exist_ok=True)
    if not args.skip_prepare:
        prepare(args.size_mib)
    set_cc(args.cc)

    rows = []
    try:
        clear_netem()
        for item in selected:
            for run_index in range(1, args.repeat + 1):
                row = run_case(
                    item,
                    run_index,
                    args.timeout,
                    args.cc,
                    args.size_mib,
                    args.chunk_mib,
                )
                rows.append(row)
                print(
                    f"{row['name']} run {run_index}: {row['mib_s']} MiB/s "
                    f"wall={row['wall_s']}s rc={row['rc']}",
                    flush=True,
                )
    finally:
        clear_netem()
        if not args.keep_cc:
            set_cc("cubic")

    csv_path = (
        RESULTS
        / f"results-{args.cc}-{args.size_mib}mib-chunk{args.chunk_mib}mib.csv"
    )
    previous = []
    if args.append and csv_path.exists():
        with csv_path.open(newline="") as handle:
            previous = list(csv.DictReader(handle))
    with csv_path.open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=FIELDS)
        writer.writeheader()
        writer.writerows(previous)
        writer.writerows(rows)
    print(f"\nwrote {csv_path}")
    summarize(rows)
    return 0


if __name__ == "__main__":
    sys.exit(main())
