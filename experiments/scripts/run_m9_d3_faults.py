#!/usr/bin/env python3
"""M9 D3: kill/resume matrix for the multi-connection QUIC product path.

Each case starts a real qsync transfer, kills either the sender or the
receiver's `qsync server` after a checkpoint has had time to appear, then
resumes the same destination with the same or a different transport/connection
count. The final file is verified with SHA-256.

Typical use:
  python3 -I experiments/scripts/run_m9_d3_faults.py --dry-run
  python3 -I experiments/scripts/run_m9_d3_faults.py \
    --config experiments/configs/m9-d3.json
"""

from __future__ import annotations

import argparse
import csv
import json
import re
import shlex
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DEFAULT_CONFIG = ROOT / "experiments" / "configs" / "m9-d3.json"
RESULTS = ROOT / "experiments" / "results" / "m9-d3"

SUMMARY_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")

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

FIELDS = [
    "case",
    "sender",
    "receiver",
    "size_mib",
    "first_protocol",
    "first_connections",
    "resume_protocol",
    "resume_connections",
    "kill_target",
    "kill_after_s",
    "first_rc",
    "first_resumed",
    "resume_rc",
    "resume_resumed",
    "resume_mib_s",
    "size_ok",
    "sha_ok",
    "note",
]

CASES = [
    {
        "name": "D3-FAULT-KILL-SENDER-QUIC-N4",
        "sender": "r02",
        "size_mib": 10240,
        "first": ("quic", 4),
        "resume": ("quic", 4),
        "kill": "sender",
        "kill_after": 10,
        "wan": True,
        "note": "old-kernel 1 Gbps WAN, kill sender after checkpoint",
    },
    {
        "name": "D3-FAULT-KILL-RECEIVER-QUIC-N4",
        "sender": "r02",
        "size_mib": 10240,
        "first": ("quic", 4),
        "resume": ("quic", 4),
        "kill": "receiver",
        "kill_after": 10,
        "wan": True,
        "note": "old-kernel 1 Gbps WAN, kill receiver server after checkpoint",
    },
    {
        "name": "D3-FAULT-RESUME-QUIC-TO-TCP",
        "sender": "r02",
        "size_mib": 10240,
        "first": ("quic", 4),
        "resume": ("tcp", 1),
        "kill": "sender",
        "kill_after": 3,
        "wan": False,
        "note": "10GE LAN reverse, QUIC N=4 resumes with TCP",
    },
    {
        "name": "D3-FAULT-RESUME-TCP-TO-QUIC",
        "sender": "r02",
        "size_mib": 10240,
        "first": ("tcp", 1),
        "resume": ("quic", 4),
        "kill": "sender",
        "kill_after": 30,
        "wan": True,
        "note": "old-kernel 1 Gbps WAN, TCP resumes with QUIC N=4",
    },
    {
        "name": "D3-FAULT-RESUME-N4-TO-N1",
        "sender": "r02",
        "size_mib": 10240,
        "first": ("quic", 4),
        "resume": ("quic", 1),
        "kill": "sender",
        "kill_after": 10,
        "wan": True,
        "note": "old-kernel 1 Gbps WAN, QUIC N=4 resumes with N=1",
    },
    {
        "name": "D3-FAULT-RESUME-N1-TO-N4",
        "sender": "r02",
        "size_mib": 10240,
        "first": ("quic", 1),
        "resume": ("quic", 4),
        "kill": "sender",
        "kill_after": 10,
        "wan": True,
        "note": "old-kernel 1 Gbps WAN, QUIC N=1 resumes with N=4",
    },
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


def dest_path(case, receiver):
    return f"{workdir(receiver)}/fault-{case['name']}.bin"


def sha256(host, path, timeout):
    result = ssh(host, f"sha256sum {shlex.quote(path)} 2>/dev/null || true", timeout)
    fields = result.stdout.split()
    return fields[0] if fields else ""


def clean_dest(receiver, dst):
    ssh(
        receiver,
        f"rm -f {shlex.quote(dst)} {shlex.quote(dst)}.qsync.part "
        f"{shlex.quote(dst)}.qsync.meta",
        timeout=120,
        check=True,
    )


def clear_netem(host):
    ssh(host, f"tc qdisc del dev {CFG['iface']} root 2>/dev/null; true")


def apply_netem(sender, connections, wan):
    clear_netem(sender)
    if not wan:
        return
    port = CFG["data_port"]
    netem = "netem delay 100ms loss 0.1% limit 100000 rate 1gbit"
    commands = [
        f"tc qdisc add dev {CFG['iface']} root handle 1: prio bands 3",
        f"tc qdisc add dev {CFG['iface']} parent 1:3 handle 30: {netem}",
        f"tc filter add dev {CFG['iface']} parent 1: protocol ip prio 1 "
        f"u32 match ip protocol 6 0xff match ip dport {port} 0xffff flowid 1:3",
    ]
    for offset in range(max(connections, 1)):
        commands.append(
            f"tc filter add dev {CFG['iface']} parent 1: protocol ip prio 1 "
            f"u32 match ip protocol 17 0xff match ip dport {port + offset} 0xffff "
            f"flowid 1:3"
        )
    for command in commands:
        ssh(sender, command, timeout=30, check=True)


def prepare():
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


def set_tcp_cc(sender):
    cc = "bbr" if CFG["hosts"][sender].get("bbr") else "cubic"
    available = ssh(
        sender, "sysctl -n net.ipv4.tcp_available_congestion_control"
    ).stdout
    if cc not in available.split():
        raise RuntimeError(f"{sender} has no {cc}: {available.strip()}")
    ssh(sender, f"sysctl -w net.ipv4.tcp_congestion_control={cc} >/dev/null", check=True)


def qsync_command(sender, protocol, connections, src, dst):
    receiver = other_host(sender)
    target = f"{CFG['hosts'][receiver]['ssh']}:{dst}"
    port = CFG["data_port"]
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
        "8",
        "--inflight-chunks",
        "1",
        "--chunk-size",
        "8MiB",
        "--protocol",
        protocol,
    ]
    if protocol == "quic":
        values.extend(
            [
                "--quic-connections",
                str(connections),
                "--quic-udp-buffer",
                "64MiB",
            ]
        )
    return " ".join(shlex.quote(value) for value in values)


def start_background(sender, command, tag):
    log = f"/tmp/qsync-d3-fault-{tag}.log"
    rcfile = f"/tmp/qsync-d3-fault-{tag}.rc"
    inner = f"{command} >{log} 2>&1; echo $? >{rcfile}"
    script = (
        f"rm -f {log} {rcfile}; "
        f"nohup bash -c {shlex.quote(inner)} </dev/null >/dev/null 2>&1 & echo $!"
    )
    result = ssh(sender, script, timeout=30)
    return log, rcfile, result.stdout.strip().splitlines()[-1]


def wait_rc(sender, rcfile, timeout):
    deadline = time.time() + timeout
    while time.time() < deadline:
        result = ssh(sender, f"cat {rcfile} 2>/dev/null", timeout=15)
        value = result.stdout.strip().splitlines()
        if value:
            try:
                return int(value[-1])
            except ValueError:
                pass
        time.sleep(1.0)
    return None


def kill_qsync(host):
    ssh(host, "pkill -9 -x qsync-d3 2>/dev/null; true", timeout=15)


def read_log(sender, log):
    return ANSI_RE.sub("", ssh(sender, f"cat {shlex.quote(log)} 2>/dev/null", timeout=30).stdout)


def parse_summary(text):
    match = SUMMARY_RE.search(text)
    if not match:
        return "", "", ""
    return match.group(4), match.group(5), match.group(3)


def base_row(case):
    sender = case["sender"]
    first_protocol, first_connections = case["first"]
    resume_protocol, resume_connections = case["resume"]
    return {
        "case": case["name"],
        "sender": sender,
        "receiver": other_host(sender),
        "size_mib": case["size_mib"],
        "first_protocol": first_protocol,
        "first_connections": first_connections,
        "resume_protocol": resume_protocol,
        "resume_connections": resume_connections,
        "kill_target": case["kill"],
        "kill_after_s": case["kill_after"],
        "first_rc": "",
        "first_resumed": "",
        "resume_rc": "",
        "resume_resumed": "",
        "resume_mib_s": "",
        "size_ok": False,
        "sha_ok": "",
        "note": case.get("note", ""),
    }


def run_case(case, args):
    sender = case["sender"]
    receiver = other_host(sender)
    size_mib = case["size_mib"]
    size_bytes = size_mib * 1024 * 1024
    src = source_path(size_mib)
    dst = dest_path(case, receiver)
    row = base_row(case)
    first_protocol, first_connections = case["first"]
    resume_protocol, resume_connections = case["resume"]

    clean_dest(receiver, dst)
    kill_qsync(sender)
    kill_qsync(receiver)
    if first_protocol == "tcp":
        set_tcp_cc(sender)
    apply_netem(sender, first_connections, case["wan"])
    try:
        command = qsync_command(sender, first_protocol, first_connections, src, dst)
        log, rcfile, pid = start_background(sender, command, f"{case['name']}-first")
        time.sleep(case["kill_after"])
        if case["kill"] == "sender":
            kill_qsync(sender)
        else:
            kill_qsync(receiver)
        rc = wait_rc(sender, rcfile, 90)
        if rc is None:
            kill_qsync(sender)
            rc = wait_rc(sender, rcfile, 15)
            row["note"] = (row["note"] + " first phase did not exit; killed").strip()
        row["first_rc"] = rc if rc is not None else ""
        first_chunks, first_resumed, _ = parse_summary(read_log(sender, log))
        row["first_resumed"] = first_resumed
        if first_chunks and first_resumed == "":
            row["first_resumed"] = "0"
        kill_qsync(sender)
        kill_qsync(receiver)
    finally:
        clear_netem(sender)

    if resume_protocol == "tcp":
        set_tcp_cc(sender)
    apply_netem(sender, resume_connections, case["wan"])
    try:
        command = qsync_command(sender, resume_protocol, resume_connections, src, dst)
        result = ssh(sender, command, timeout=args.timeout)
        text = ANSI_RE.sub("", result.stdout + "\n" + result.stderr)
        row["resume_rc"] = result.returncode
        chunks, resumed, mib_s = parse_summary(text)
        row["resume_resumed"] = resumed
        row["resume_mib_s"] = mib_s
        if chunks and resumed == "":
            row["resume_resumed"] = "0"
        stat = ssh(
            receiver, f"stat -c %s {shlex.quote(dst)} 2>/dev/null || echo 0", timeout=60
        ).stdout.strip()
        row["size_ok"] = stat.isdigit() and int(stat) == size_bytes
        key = (sender, size_mib)
        if not SOURCE_HASH.get(key):
            SOURCE_HASH[key] = sha256(sender, src, 600.0)
        dest_hash = sha256(receiver, dst, 600.0)
        row["sha_ok"] = bool(SOURCE_HASH.get(key)) and SOURCE_HASH[key] == dest_hash
        if not row["sha_ok"]:
            row["note"] = (row["note"] + " sha256 mismatch").strip()
    finally:
        clear_netem(sender)

    if not args.keep_outputs and row["sha_ok"]:
        clean_dest(receiver, dst)
    return row


def write_csv(rows, path):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=FIELDS, extrasaction="ignore")
        writer.writeheader()
        writer.writerows(rows)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--config", default=str(DEFAULT_CONFIG))
    parser.add_argument("--cases", default="", help="comma-separated name prefixes")
    parser.add_argument("--timeout", type=float, default=2400.0)
    parser.add_argument("--out", default="")
    parser.add_argument("--dry-run", action="store_true")
    parser.add_argument("--keep-outputs", action="store_true")
    args = parser.parse_args()

    global CFG
    with open(args.config) as handle:
        CFG = json.load(handle)

    prefixes = [prefix.strip() for prefix in args.cases.split(",") if prefix.strip()]
    cases = [
        case
        for case in CASES
        if not prefixes or any(case["name"].startswith(prefix) for prefix in prefixes)
    ]
    if not cases:
        print("no matching cases", file=sys.stderr)
        return 2
    if args.dry_run:
        for case in cases:
            print(
                f"{case['name']}: sender={case['sender']} "
                f"size={case['size_mib']}mib first={case['first']} "
                f"resume={case['resume']} kill={case['kill']} "
                f"after={case['kill_after']}s wan={case['wan']}"
            )
        return 0

    RESULTS.mkdir(parents=True, exist_ok=True)
    out_path = (
        Path(args.out)
        if args.out
        else RESULTS
        / f"faults-{time.strftime('%Y%m%d-%H%M%S', time.gmtime())}.csv"
    )
    rows = []
    prepare()
    record_cc()
    try:
        for case in cases:
            try:
                row = run_case(case, args)
            except RuntimeError as error:
                row = base_row(case)
                row["note"] = (row["note"] + f" {error}").strip()
            rows.append(row)
            write_csv(rows, out_path)
            print(
                f"{row['case']}: first_rc={row['first_rc']} "
                f"first_resumed={row['first_resumed']} "
                f"resume_rc={row['resume_rc']} "
                f"resume_resumed={row['resume_resumed']} "
                f"size_ok={row['size_ok']} sha_ok={row['sha_ok']}",
                flush=True,
            )
    finally:
        restore_cc()
        for host in ("r01", "r02"):
            clear_netem(host)

    write_csv(rows, out_path)
    print(f"\nwrote {out_path}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
