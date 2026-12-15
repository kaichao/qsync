#!/usr/bin/env python3
"""M9 W2/P6 controlled QUIC library A/B runner.

The local mode only uploads this runner and the merged config to the control
host and starts a detached queue there. The remote mode drives both hosts:
server and client are the unified P6 prototype binaries, netem is applied on
the sender egress for the selected QUIC UDP ports, and raw results stay under
the remote out directory until fetched with --fetch.

No product default is changed. Main and regression phases write to separate
remote out directories; regression is only launched after the main gate is
evaluated.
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
DEFAULT_CONFIG = ROOT / "experiments" / "configs" / "m9-w2-p6.json"
REMOTE_DIR = "/root/m9/w2-p6"

CLIENT_WRAP_RE = re.compile(r"P6_CLIENT_RC=(\d+)\s+P6_CLIENT_WALL_NS=(\d+)")
W2P6_MARK = "w2-p6:"

FIELDS = [
    "phase",
    "group",
    "case",
    "cell",
    "variant",
    "run",
    "sender",
    "receiver",
    "direction",
    "connections",
    "streams",
    "total_udp_buffer_mib",
    "udp_buffer_mib",
    "size_mib",
    "delay_ms",
    "loss_pct",
    "rate",
    "cc",
    "rc",
    "client_rc",
    "server_rc",
    "completed_ok",
    "wall_s",
    "mib_s",
    "client_wall_s",
    "client_mib_s",
    "server_wall_s",
    "server_mib_s",
    "size_ok",
    "sha_ok",
    "source_sha256",
    "dest_sha256",
    "client_handshake_ms_max",
    "client_cpu_s",
    "server_cpu_s",
    "client_utime_ticks",
    "client_stime_ticks",
    "server_utime_ticks",
    "server_stime_ticks",
    "client_thread_cpu_ms",
    "server_thread_cpu_ms",
    "client_rss_kib",
    "server_rss_kib",
    "client_rtt_ms_max",
    "client_cwnd_max",
    "client_lost_packets",
    "client_sent_packets",
    "client_udp_tx",
    "client_udp_rx",
    "server_rtt_ms_max",
    "server_cwnd_max",
    "server_lost_packets",
    "server_sent_packets",
    "server_udp_tx",
    "server_udp_rx",
    "binary_sha256",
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

CFG = {}
CONTROL_HOST = ""
HOSTS = []
ORIG_SYSCTL = {}
CLK_TCK = {}
ENV_INFO = {}
SOURCE_HASH = {}
BINARY_SHA = {}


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
            "command failed (%s): %s\n%s"
            % (result.returncode, " ".join(command), result.stderr[-2000:])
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


def other_host(host, hosts=None):
    for name in hosts if hosts is not None else HOSTS:
        if name != host:
            return name
    raise RuntimeError("need two hosts")


def workdir():
    return CFG.get("workdir") or CFG["source_dir"]


def source_dir():
    return CFG["source_dir"]


def source_path(size_mib):
    return "%s/source-%smib.bin" % (source_dir(), size_mib)


def dest_path(case, variant, run_index):
    return "%s/p6-%s-%s-%s.bin" % (
        workdir(),
        case["name"],
        variant,
        run_index,
    )


def load_merged_config(path):
    raw = json.loads(Path(path).read_text())
    if raw.get("_merged"):
        return raw
    base_ref = raw.get("base_config")
    if not base_ref:
        cfg = dict(raw)
        cfg["_merged"] = True
        return cfg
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


def validate_case(case, cfg):
    name = case.get("name") or ""
    if not name:
        raise RuntimeError("case missing name")
    sender = case.get("sender")
    if sender not in cfg["hosts"]:
        raise RuntimeError("%s: unknown sender %r" % (name, sender))
    size_mib = int(case["size_mib"])
    if size_mib <= 0:
        raise RuntimeError("%s: invalid size_mib %s" % (name, size_mib))
    connections = int(case.get("connections", 1))
    if connections < 1 or connections > 32:
        raise RuntimeError("%s: invalid connections %s" % (name, connections))
    streams = int(case.get("streams", cfg.get("streams", 8)))
    if streams < connections or streams > 64:
        raise RuntimeError("%s: invalid streams %s" % (name, streams))
    total_buffer = int(
        case.get("total_udp_buffer_mib", cfg.get("total_udp_buffer_mib", 64))
    )
    if total_buffer < 1 or total_buffer % connections != 0:
        raise RuntimeError(
            "%s: total_udp_buffer_mib %s not divisible by connections %s"
            % (name, total_buffer, connections)
        )
    per_socket = total_buffer // connections
    if per_socket < 1 or per_socket > 512:
        raise RuntimeError("%s: invalid per-socket buffer %s" % (name, per_socket))
    base_port = int(cfg.get("data_port", 41300))
    if base_port + connections - 1 > 65535:
        raise RuntimeError("%s: port range overflow" % name)
    repeat = int(case.get("repeat", 1 if case.get("warmup") else 3))
    if repeat < 1:
        raise RuntimeError("%s: invalid repeat %s" % (name, repeat))


def filter_cases(cases, args, cfg):
    prefixes = [p.strip() for p in (args.cells or "").split(",") if p.strip()]
    want_variants = [p.strip() for p in (args.variants or "").split(",") if p.strip()]
    known = cfg.get("binaries", {})
    for variant in want_variants:
        if variant not in known:
            raise RuntimeError("unknown variant %r" % variant)
    selected = []
    for case in cases:
        if case.get("disabled"):
            continue
        if args.phase and case.get("phase", "main") != args.phase:
            continue
        if prefixes and not any(case["name"].startswith(p) for p in prefixes):
            continue
        item = dict(case)
        variants = list(item.get("variants") or list(known.keys()))
        if want_variants:
            variants = [v for v in variants if v in want_variants]
        if not variants:
            continue
        for variant in variants:
            if variant not in known:
                raise RuntimeError(
                    "%s: unknown variant %r" % (case.get("name"), variant)
                )
        item["variants"] = variants
        validate_case(item, cfg)
        selected.append(item)
    return selected


def phase_order(cases):
    order = []
    for case in cases:
        phase = case.get("phase", "main")
        if phase not in order:
            order.append(phase)
    return order


def expand_cell(case):
    variants = list(case["variants"])
    repeat = int(case.get("repeat", 1 if case.get("warmup") else 3))
    warmup = bool(case.get("warmup"))
    items = []
    for round_index in range(repeat):
        shift = round_index % len(variants)
        order = variants[shift:] + variants[:shift]
        for variant in order:
            items.append(
                {
                    "case": case,
                    "variant": variant,
                    "run": round_index + 1,
                    "warmup": warmup,
                }
            )
    return items


def expand_phase_schedule(cases, phase):
    phase_cases = [c for c in cases if c.get("phase", "main") == phase]
    warmups = [c for c in phase_cases if c.get("warmup")]
    measured = [c for c in phase_cases if not c.get("warmup")]
    schedule = []
    for case in warmups:
        schedule.extend(expand_cell(case))
    for case in measured:
        schedule.extend(expand_cell(case))
    return schedule


def safe_tag(case, variant, run_index):
    raw = "%s-%s-%s" % (case["name"], variant, run_index)
    return re.sub(r"[^A-Za-z0-9_.-]", "_", raw)


def upload_text(host, path, content):
    payload = base64.b64encode(content.encode()).decode()
    parent = str(Path(path).parent)
    command = (
        "mkdir -p %s; printf '%%s' %s | base64 -d > %s; chmod 755 %s"
        % (
            shlex.quote(parent),
            shlex.quote(payload),
            shlex.quote(path),
            shlex.quote(path),
        )
    )
    call_on(host, command, timeout=60, check=True)


def ensure_source(host, size_mib):
    path = source_path(size_mib)
    seed = "%s/seed-64mib.bin" % source_dir()
    copies = size_mib // 64
    if copies < 1:
        raise RuntimeError("source size %s MiB is smaller than 64 MiB seed" % size_mib)
    expected = size_mib * 1024 * 1024
    command = (
        "mkdir -p %s %s; "
        "if [ ! -f %s ] || [ \"$(stat -c %%s %s 2>/dev/null)\" != \"%s\" ]; then "
        "[ -f %s ] || dd if=/dev/urandom of=%s bs=1M count=64 2>/dev/null; "
        "rm -f %s; "
        "for i in $(seq 1 %s); do cat %s; done > %s; "
        "fi; stat -c %%s %s"
        % (
            shlex.quote(source_dir()),
            shlex.quote(workdir()),
            shlex.quote(path),
            shlex.quote(path),
            expected,
            shlex.quote(seed),
            shlex.quote(seed),
            shlex.quote(path),
            copies,
            shlex.quote(seed),
            shlex.quote(path),
            shlex.quote(path),
        )
    )
    result = call_on(host, command, timeout=900, check=True)
    actual = int(result.stdout.strip().splitlines()[-1])
    if actual != expected:
        raise RuntimeError(
            "%s:%s has %s bytes, expected %s" % (host, path, actual, expected)
        )


def source_sha256(host, size_mib):
    key = (host, size_mib)
    if key not in SOURCE_HASH:
        path = source_path(size_mib)
        result = call_on(
            host,
            "sha256sum %s 2>/dev/null || true" % shlex.quote(path),
            timeout=300,
        )
        fields = result.stdout.split()
        SOURCE_HASH[key] = fields[0] if fields else ""
    return SOURCE_HASH[key]


def sha256_on(host, path):
    result = call_on(
        host,
        "sha256sum %s 2>/dev/null || true" % shlex.quote(path),
        timeout=300,
    )
    fields = result.stdout.split()
    return fields[0] if fields else ""


def clear_netem(host):
    try:
        call_on(
            host,
            "tc qdisc del dev %s root 2>/dev/null; true"
            % shlex.quote(CFG["iface"]),
            timeout=30,
        )
    except Exception:
        pass


def apply_netem(host, case):
    clear_netem(host)
    if not case.get("delay_ms") and not case.get("loss_pct") and not case.get("rate"):
        return
    loss = "loss %g%%" % case.get("loss_pct", 0)
    netem = "netem delay %sms %s limit 100000" % (case["delay_ms"], loss)
    if case.get("rate"):
        netem += " rate %s" % case["rate"]
    port = int(CFG["data_port"])
    connections = max(int(case.get("connections", 1)), 1)
    iface = CFG["iface"]
    commands = [
        "tc qdisc add dev %s root handle 1: prio bands 3"
        % shlex.quote(iface),
        "tc qdisc add dev %s parent 1:3 handle 30: %s"
        % (shlex.quote(iface), netem),
    ]
    for offset in range(connections):
        commands.append(
            "tc filter add dev %s parent 1: protocol ip prio 1 "
            "u32 match ip protocol 17 0xff match ip dport %s 0xffff flowid 1:3"
            % (shlex.quote(iface), port + offset)
        )
    for command in commands:
        call_on(host, command, timeout=30, check=True)


def restore_all():
    for host in HOSTS:
        clear_netem(host)
        if host in ORIG_SYSCTL and len(ORIG_SYSCTL[host]) >= 2:
            try:
                rmem, wmem = ORIG_SYSCTL[host][0], ORIG_SYSCTL[host][1]
                call_on(
                    host,
                    "sysctl -w net.core.rmem_max=%s net.core.wmem_max=%s "
                    ">/dev/null 2>&1; true" % (int(rmem), int(wmem)),
                    timeout=30,
                )
            except Exception:
                pass


def prepare(cases, out_dir):
    global ORIG_SYSCTL, CLK_TCK, ENV_INFO, SOURCE_HASH, BINARY_SHA
    ORIG_SYSCTL = {}
    CLK_TCK = {}
    ENV_INFO = {}
    SOURCE_HASH = {}
    BINARY_SHA = {}
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "logs").mkdir(exist_ok=True)

    cfg = CFG
    iface = cfg["iface"]
    variants = []
    for case in cases:
        for variant in case["variants"]:
            if variant not in variants:
                variants.append(variant)
    variants = sorted(variants)
    binaries = {v: cfg["binaries"][v] for v in variants}
    cert_path = cfg["cert"]
    key_path = cfg["key"]
    rmem = int(cfg.get("rmem_max_bytes", 268435456))
    env = {}

    for host in HOSTS:
        clear_netem(host)
        call_on(
            host,
            "rm -rf %s && mkdir -p %s %s"
            % (
                shlex.quote(workdir()),
                shlex.quote(workdir()),
                shlex.quote(source_dir()),
            ),
            timeout=120,
            check=True,
        )
        orig_out = call_on(
            host,
            "sysctl -n net.core.rmem_max net.core.wmem_max 2>/dev/null || true",
            timeout=30,
        ).stdout
        ORIG_SYSCTL[host] = [
            line.strip() for line in orig_out.splitlines() if line.strip()
        ]
        call_on(
            host,
            "sysctl -w net.core.rmem_max=%s net.core.wmem_max=%s >/dev/null"
            % (rmem, rmem),
            timeout=30,
            check=True,
        )
        clk_text = call_on(
            host, "getconf CLK_TCK 2>/dev/null || echo 100", timeout=30
        ).stdout.strip()
        clk = int(clk_text.splitlines()[-1]) if clk_text.isdigit() else 100
        CLK_TCK[host] = clk
        kernel = call_on(host, "uname -r", timeout=30, check=True).stdout.strip()
        nproc = call_on(
            host, "nproc 2>/dev/null || getconf _NPROCESSORS_ONLN", timeout=30
        ).stdout.strip()
        mtu = call_on(
            host,
            "cat /sys/class/net/%s/mtu 2>/dev/null || true" % shlex.quote(iface),
            timeout=30,
        ).stdout.strip()
        have_readelf = (
            call_on(
                host,
                "command -v readelf >/dev/null 2>&1 && echo yes || echo no",
                timeout=30,
            ).stdout.strip()
            == "yes"
        )
        host_bins = {}
        for variant in variants:
            binary = binaries[variant]
            probe = call_on(
                host,
                "test -x %s && echo ok || echo missing" % shlex.quote(binary),
                timeout=30,
            ).stdout.strip()
            if probe != "ok":
                raise RuntimeError("%s: binary missing or not executable: %s" % (host, binary))
            sha = call_on(
                host, "sha256sum %s" % shlex.quote(binary), timeout=60, check=True
            ).stdout.split()[0]
            size_text = call_on(
                host, "stat -c %%s %s" % shlex.quote(binary), timeout=30, check=True
            ).stdout.strip()
            size = int(size_text)
            file_text = call_on(
                host, "file %s 2>/dev/null || true" % shlex.quote(binary), timeout=30
            ).stdout.strip()
            needed_text = ""
            interp_text = ""
            ldd_text = ""
            if have_readelf:
                needed_text = call_on(
                    host,
                    "readelf -d %s 2>/dev/null | grep NEEDED || true"
                    % shlex.quote(binary),
                    timeout=30,
                ).stdout.strip()
                interp_text = call_on(
                    host,
                    "readelf -l %s 2>/dev/null | grep INTERP || true"
                    % shlex.quote(binary),
                    timeout=30,
                ).stdout.strip()
                static_ok = not needed_text and not interp_text
            else:
                ldd_text = call_on(
                    host,
                    "ldd %s 2>&1 || true" % shlex.quote(binary),
                    timeout=30,
                ).stdout.strip()
                static_ok = "=>" not in ldd_text and (
                    "not a dynamic executable" in ldd_text
                    or "statically linked" in ldd_text
                    or "static-pie" in ldd_text
                )
            if not static_ok:
                raise RuntimeError(
                    "%s: %s is not static (needed=%r interp=%r ldd=%r file=%r)"
                    % (host, variant, needed_text, interp_text, ldd_text, file_text)
                )
            host_bins[variant] = {
                "path": binary,
                "sha256": sha,
                "size": size,
                "static_ok": static_ok,
                "file": file_text,
                "needed": needed_text,
                "interp": interp_text,
                "ldd": ldd_text,
            }
        cert_ok = call_on(
            host,
            "test -f %s && echo ok || echo missing" % shlex.quote(cert_path),
            timeout=30,
        ).stdout.strip()
        if cert_ok != "ok":
            raise RuntimeError("%s: missing certificate %s" % (host, cert_path))
        key_ok = call_on(
            host,
            "test -f %s && echo ok || echo missing" % shlex.quote(key_path),
            timeout=30,
        ).stdout.strip()
        if key_ok != "ok":
            raise RuntimeError("%s: missing private key %s" % (host, key_path))
        cert_sha = call_on(
            host, "sha256sum %s" % shlex.quote(cert_path), timeout=60, check=True
        ).stdout.split()[0]
        key_sha = call_on(
            host, "sha256sum %s" % shlex.quote(key_path), timeout=60, check=True
        ).stdout.split()[0]
        env[host] = {
            "kernel": kernel,
            "nproc": nproc,
            "mtu": mtu,
            "clk_tck": clk,
            "tcp_cc": call_on(
                host, "sysctl -n net.ipv4.tcp_congestion_control", timeout=30
            ).stdout.strip(),
            "sysctl_orig": ORIG_SYSCTL[host],
            "binaries": host_bins,
            "cert": {"path": cert_path, "sha256": cert_sha},
            "key": {"path": key_path, "sha256": key_sha},
        }

    for variant in variants:
        shas = {env[host]["binaries"][variant]["sha256"] for host in HOSTS}
        if len(shas) != 1:
            raise RuntimeError(
                "binary hashes differ for %s: %s"
                % (variant, {h: env[h]["binaries"][variant]["sha256"] for h in HOSTS})
            )
        BINARY_SHA[variant] = list(shas)[0]
    cert_shas = {env[host]["cert"]["sha256"] for host in HOSTS}
    if len(cert_shas) != 1:
        raise RuntimeError("certificate hashes differ across hosts")
    key_shas = {env[host]["key"]["sha256"] for host in HOSTS}
    if len(key_shas) != 1:
        raise RuntimeError("private key hashes differ across hosts")

    sources = set()
    for case in cases:
        sources.add((case["sender"], int(case["size_mib"])))
    for host, size_mib in sorted(sources):
        ensure_source(host, size_mib)

    ENV_INFO = env
    (out_dir / "env.json").write_text(json.dumps(env, indent=2))
    print(
        "prepared env:",
        json.dumps(
            {
                h: {
                    "kernel": env[h]["kernel"],
                    "nproc": env[h]["nproc"],
                    "mtu": env[h]["mtu"],
                    "clk_tck": env[h]["clk_tck"],
                    "binaries": {
                        v: {
                            "sha256": env[h]["binaries"][v]["sha256"],
                            "size": env[h]["binaries"][v]["size"],
                            "static_ok": env[h]["binaries"][v]["static_ok"],
                            "file": env[h]["binaries"][v]["file"],
                        }
                        for v in variants
                    },
                }
                for h in HOSTS
            },
            indent=2,
        ),
        flush=True,
    )
    return env


def base_row(case, variant, run_index):
    sender = case["sender"]
    receiver = other_host(sender)
    direction = "fwd" if sender == HOSTS[0] else "rev"
    connections = int(case.get("connections", 1))
    streams = int(case.get("streams", CFG.get("streams", 8)))
    total_buffer = int(
        case.get("total_udp_buffer_mib", CFG.get("total_udp_buffer_mib", 64))
    )
    per_socket = total_buffer // connections
    row = {key: "" for key in FIELDS}
    row.update(
        {
            "phase": case.get("phase", "main"),
            "group": case.get("group", ""),
            "case": case["name"],
            "cell": case["name"],
            "variant": variant,
            "run": run_index,
            "sender": sender,
            "receiver": receiver,
            "direction": direction,
            "connections": connections,
            "streams": streams,
            "total_udp_buffer_mib": total_buffer,
            "udp_buffer_mib": per_socket,
            "size_mib": int(case["size_mib"]),
            "delay_ms": case["delay_ms"],
            "loss_pct": case["loss_pct"],
            "rate": case.get("rate") or "unlimited",
            "cc": case.get("cc", "bbr"),
            "rc": 1,
            "client_rc": "",
            "server_rc": "",
            "completed_ok": False,
            "size_ok": False,
            "sha_ok": "",
            "binary_sha256": BINARY_SHA.get(variant, ""),
            "note": case.get("note", ""),
        }
    )
    return row


def append_note(note, extra):
    if note:
        return note + "; " + extra
    return extra


def parse_h2_lines(text):
    lines = []
    for raw in text.splitlines():
        index = raw.find(W2P6_MARK)
        if index < 0:
            continue
        rest = raw[index + len(W2P6_MARK):].strip()
        record = {}
        for token in rest.split():
            if "=" not in token:
                continue
            key, value = token.split("=", 1)
            record[key] = value
        if record:
            lines.append(record)
    return lines


def float_safe(value, default=0.0):
    try:
        return float(value)
    except (TypeError, ValueError):
        return default


def int_safe(value, default=0):
    try:
        return int(float(value))
    except (TypeError, ValueError):
        return default


def summarize_role(lines, role):
    aggregates = [
        item
        for item in lines
        if item.get("role") == role and "connections" in item
    ]
    shards = [
        item
        for item in lines
        if item.get("role") == role and "conn" in item and "connections" not in item
    ]
    summary = {"aggregate": aggregates[-1] if aggregates else None, "shards": shards}
    if summary["aggregate"]:
        aggregate = summary["aggregate"]
        summary["wall_s"] = float_safe(aggregate.get("wall_s"))
        summary["mib_s"] = float_safe(aggregate.get("mib_s"))
        summary["utime"] = int_safe(aggregate.get("process_utime_ticks"))
        summary["stime"] = int_safe(aggregate.get("process_stime_ticks"))
        summary["rss_kib"] = int_safe(aggregate.get("rss_kib"))
        if aggregate.get("variant"):
            summary["variant"] = aggregate.get("variant")
    if shards:
        summary["handshake_ms_max"] = max(
            float_safe(item.get("handshake_ms")) for item in shards
        )
        summary["rtt_ms_max"] = max(
            float_safe(item.get("rtt_ms")) for item in shards
        )
        summary["cwnd_max"] = max(int_safe(item.get("cwnd")) for item in shards)
        summary["lost_packets"] = sum(
            int_safe(item.get("lost_packets")) for item in shards
        )
        summary["sent_packets"] = sum(
            int_safe(item.get("sent_packets")) for item in shards
        )
        summary["udp_tx"] = sum(int_safe(item.get("udp_tx")) for item in shards)
        summary["udp_rx"] = sum(int_safe(item.get("udp_rx")) for item in shards)
        summary["thread_cpu_ms_sum"] = round(
            sum(float_safe(item.get("cpu_ms")) for item in shards), 1
        )
    return summary


def fill_row(row, client_text, server_text, client_rc, server_rc):
    client = summarize_role(parse_h2_lines(client_text), "client")
    server = summarize_role(parse_h2_lines(server_text), "server")
    row["client_rc"] = client_rc
    row["server_rc"] = server_rc
    if client["aggregate"]:
        row["client_wall_s"] = round(client["wall_s"], 3)
        row["client_mib_s"] = round(client["mib_s"], 2)
        row["client_utime_ticks"] = client["utime"]
        row["client_stime_ticks"] = client["stime"]
        clk = CLK_TCK.get(row["sender"], 100) or 100
        row["client_cpu_s"] = round((client["utime"] + client["stime"]) / float(clk), 3)
        row["client_rss_kib"] = client["rss_kib"]
    if server["aggregate"]:
        row["server_wall_s"] = round(server["wall_s"], 3)
        row["server_mib_s"] = round(server["mib_s"], 2)
        row["server_utime_ticks"] = server["utime"]
        row["server_stime_ticks"] = server["stime"]
        clk = CLK_TCK.get(row["receiver"], 100) or 100
        row["server_cpu_s"] = round((server["utime"] + server["stime"]) / float(clk), 3)
        row["server_rss_kib"] = server["rss_kib"]
    row["wall_s"] = (
        row["client_wall_s"] if row["client_wall_s"] != "" else row["server_wall_s"]
    )
    row["mib_s"] = row["client_mib_s"] if row["client_mib_s"] != "" else row["server_mib_s"]
    completed = bool(
        client["aggregate"]
        and server["aggregate"]
        and client_rc == 0
        and server_rc == 0
    )
    row["completed_ok"] = completed
    row["rc"] = 0 if completed else 1
    if client["shards"]:
        row["client_handshake_ms_max"] = round(client["handshake_ms_max"], 1)
        row["client_thread_cpu_ms"] = client["thread_cpu_ms_sum"]
        row["client_rtt_ms_max"] = round(client["rtt_ms_max"], 3)
        row["client_cwnd_max"] = client["cwnd_max"]
        row["client_lost_packets"] = client["lost_packets"]
        row["client_sent_packets"] = client["sent_packets"]
        row["client_udp_tx"] = client["udp_tx"]
        row["client_udp_rx"] = client["udp_rx"]
    if server["shards"]:
        row["server_thread_cpu_ms"] = server["thread_cpu_ms_sum"]
        row["server_rtt_ms_max"] = round(server["rtt_ms_max"], 3)
        row["server_cwnd_max"] = server["cwnd_max"]
        row["server_lost_packets"] = server["lost_packets"]
        row["server_sent_packets"] = server["sent_packets"]
        row["server_udp_tx"] = server["udp_tx"]
        row["server_udp_rx"] = server["udp_rx"]
    return row


def server_command(case, variant, dst):
    connections = int(case.get("connections", 1))
    streams = int(case.get("streams", CFG.get("streams", 8)))
    total_buffer = int(
        case.get("total_udp_buffer_mib", CFG.get("total_udp_buffer_mib", 64))
    )
    per_socket = total_buffer // connections
    base_port = int(CFG["data_port"])
    size_bytes = int(case["size_mib"]) * 1024 * 1024
    values = [
        CFG["binaries"][variant],
        "server",
        "--listen",
        "0.0.0.0:%s" % base_port,
        "--expect-bytes",
        str(size_bytes),
        "--output",
        dst,
        "--streams",
        str(streams),
        "--connections",
        str(connections),
        "--cc",
        case.get("cc", "bbr"),
        "--udp-buffer-mib",
        str(per_socket),
        "--cert",
        CFG["cert"],
        "--key",
        CFG["key"],
    ]
    return " ".join(shlex.quote(value) for value in values)


def client_command(case, variant, receiver):
    connections = int(case.get("connections", 1))
    streams = int(case.get("streams", CFG.get("streams", 8)))
    total_buffer = int(
        case.get("total_udp_buffer_mib", CFG.get("total_udp_buffer_mib", 64))
    )
    per_socket = total_buffer // connections
    base_port = int(CFG["data_port"])
    receiver_ip = CFG["hosts"][receiver]["ip"]
    values = [
        CFG["binaries"][variant],
        "client",
        "--connect",
        "%s:%s" % (receiver_ip, base_port),
        "--source",
        source_path(int(case["size_mib"])),
        "--streams",
        str(streams),
        "--connections",
        str(connections),
        "--cc",
        case.get("cc", "bbr"),
        "--udp-buffer-mib",
        str(per_socket),
        "--cert",
        CFG["cert"],
    ]
    return " ".join(shlex.quote(value) for value in values)


def run_case(case, variant, run_index, out_dir, args):
    sender = case["sender"]
    receiver = other_host(sender)
    size_mib = int(case["size_mib"])
    size_bytes = size_mib * 1024 * 1024
    dst = dest_path(case, variant, run_index)
    tag = safe_tag(case, variant, run_index)
    row = base_row(case, variant, run_index)
    binary = CFG["binaries"][variant]
    proc_name = Path(binary).name[:15]
    prefix = "/tmp/qsync-p6-%s" % tag
    server_script = prefix + ".server.sh"
    server_log = prefix + ".server.log"
    server_rc_path = prefix + ".server.rc"
    server_pid = prefix + ".server.pid"
    client_script = prefix + ".client.sh"
    client_log = prefix + ".client.log"

    try:
        for host in (sender, receiver):
            call_on(
                host,
                "pkill -x %s 2>/dev/null || true; sleep 0.1; true"
                % shlex.quote(proc_name),
                timeout=30,
            )
        call_on(
            receiver,
            "rm -f %s %s %s %s %s %s %s"
            % (
                shlex.quote(dst),
                shlex.quote(server_script),
                shlex.quote(server_log),
                shlex.quote(server_rc_path),
                shlex.quote(server_pid),
                shlex.quote(client_script),
                shlex.quote(client_log),
            ),
            timeout=120,
            check=True,
        )
        call_on(
            sender,
            "rm -f %s %s"
            % (shlex.quote(client_script), shlex.quote(client_log)),
            timeout=60,
            check=True,
        )

        apply_netem(sender, case)

        server_cmd = server_command(case, variant, dst)
        server_content = (
            "#!/bin/bash\n"
            "%s > %s 2>&1\n"
            "status=$?\n"
            "printf '%%s\\n' \"$status\" > %s\n"
            "exit \"$status\"\n"
            % (
                server_cmd,
                shlex.quote(server_log),
                shlex.quote(server_rc_path),
            )
        )
        upload_text(receiver, server_script, server_content)
        start_cmd = (
            "rm -f %s %s %s; "
            "if command -v setsid >/dev/null 2>&1; then "
            "nohup setsid bash %s >/dev/null 2>&1 < /dev/null & "
            "else "
            "nohup bash %s >/dev/null 2>&1 < /dev/null & "
            "fi; "
            "echo $! > %s; cat %s"
            % (
                shlex.quote(server_log),
                shlex.quote(server_rc_path),
                shlex.quote(server_pid),
                shlex.quote(server_script),
                shlex.quote(server_script),
                shlex.quote(server_pid),
                shlex.quote(server_pid),
            )
        )
        call_on(receiver, start_cmd, timeout=60, check=True)

        ready = False
        last_probe = ""
        deadline = time.time() + 10.0
        while time.time() < deadline:
            probe_cmd = (
                "if [ -f %s ]; then echo rc=$(cat %s); "
                "elif pgrep -x %s >/dev/null 2>&1; then echo running; "
                "else echo pending; fi"
                % (
                    shlex.quote(server_rc_path),
                    shlex.quote(server_rc_path),
                    shlex.quote(proc_name),
                )
            )
            probe = call_on(receiver, probe_cmd, timeout=30)
            probe_lines = probe.stdout.strip().splitlines()
            last_probe = probe_lines[-1] if probe_lines else ""
            if last_probe.startswith("rc="):
                preview = call_on(
                    receiver,
                    "cat %s 2>/dev/null | tail -n 20 || true"
                    % shlex.quote(server_log),
                    timeout=30,
                ).stdout.strip()
                raise RuntimeError(
                    "server exited before client: %s %s" % (last_probe, preview)
                )
            if last_probe == "running":
                ready = True
                break
            time.sleep(0.1)
        if not ready:
            raise RuntimeError("server did not become ready: %s" % last_probe)

        client_cmd = client_command(case, variant, receiver)
        client_content = (
            "#!/bin/bash\n"
            "start_ns=$(date +%%s%%N)\n"
            "%s > %s 2>&1\n"
            "status=$?\n"
            "end_ns=$(date +%%s%%N)\n"
            "echo \"P6_CLIENT_RC=$status P6_CLIENT_WALL_NS=$((end_ns - start_ns))\"\n"
            "exit \"$status\"\n"
            % (client_cmd, shlex.quote(client_log))
        )
        upload_text(sender, client_script, client_content)
        client_result = call_on(
            sender,
            "bash %s" % shlex.quote(client_script),
            timeout=args.timeout,
        )
        wrapper_text = client_result.stdout + "\n" + client_result.stderr
        (out_dir / "logs" / ("%s.wrapper.txt" % tag)).write_text(wrapper_text)
        match = CLIENT_WRAP_RE.search(wrapper_text)
        if match:
            client_rc = int(match.group(1))
        elif client_result.returncode == 124:
            client_rc = 124
            row["note"] = append_note(row["note"], "client timeout")
        else:
            client_rc = client_result.returncode if client_result.returncode != 0 else 1

        if client_rc == 0:
            wait_cmd = (
                "for i in $(seq 1 450); do [ -f %s ] && break; sleep 0.2; done; "
                "if [ -f %s ]; then cat %s; else echo timeout; fi"
                % (
                    shlex.quote(server_rc_path),
                    shlex.quote(server_rc_path),
                    shlex.quote(server_rc_path),
                )
            )
            wait_result = call_on(receiver, wait_cmd, timeout=120)
            rc_lines = wait_result.stdout.strip().splitlines()
            rc_text = rc_lines[-1] if rc_lines else "timeout"
            if rc_text.isdigit():
                server_rc = int(rc_text)
            else:
                server_rc = 1
                row["note"] = append_note(row["note"], "server completion timeout")
                call_on(
                    receiver,
                    "pkill -x %s 2>/dev/null || true" % shlex.quote(proc_name),
                    timeout=15,
                )
        else:
            call_on(
                receiver,
                "pkill -x %s 2>/dev/null || true" % shlex.quote(proc_name),
                timeout=15,
            )
            time.sleep(0.2)
            rc_text = call_on(
                receiver,
                "cat %s 2>/dev/null || echo missing" % shlex.quote(server_rc_path),
                timeout=30,
            ).stdout.strip()
            server_rc = int(rc_text) if rc_text.isdigit() else 1

        client_log_text = call_on(
            sender,
            "cat %s 2>/dev/null || true" % shlex.quote(client_log),
            timeout=60,
        ).stdout
        server_log_text = call_on(
            receiver,
            "cat %s 2>/dev/null || true" % shlex.quote(server_log),
            timeout=60,
        ).stdout
        (out_dir / "logs" / ("%s.client.log" % tag)).write_text(client_log_text)
        (out_dir / "logs" / ("%s.server.log" % tag)).write_text(server_log_text)
        fill_row(row, client_log_text, server_log_text, client_rc, server_rc)

        stat_text = call_on(
            receiver,
            "stat -c %%s %s 2>/dev/null || echo 0" % shlex.quote(dst),
            timeout=60,
        ).stdout.strip()
        row["size_ok"] = stat_text.isdigit() and int(stat_text) == size_bytes
        if case.get("verify"):
            if row["size_ok"]:
                src_hash = source_sha256(sender, size_mib)
                dst_hash = sha256_on(receiver, dst)
                row["source_sha256"] = src_hash
                row["dest_sha256"] = dst_hash
                row["sha_ok"] = bool(src_hash) and src_hash == dst_hash
                if not row["sha_ok"]:
                    row["note"] = append_note(row["note"], "sha256 mismatch")
            else:
                row["sha_ok"] = False
                row["note"] = append_note(row["note"], "size mismatch")
        elif not row["size_ok"]:
            row["note"] = append_note(row["note"], "size mismatch")
        return row
    finally:
        try:
            clear_netem(sender)
        except Exception:
            pass
        cleanup_paths = [
            server_script,
            server_log,
            server_rc_path,
            server_pid,
            client_script,
            client_log,
        ]
        for host in (sender, receiver):
            try:
                call_on(
                    host,
                    "pkill -x %s 2>/dev/null || true; rm -f %s"
                    % (
                        shlex.quote(proc_name),
                        " ".join(shlex.quote(path) for path in cleanup_paths),
                    ),
                    timeout=30,
                )
            except Exception:
                pass
        if not args.keep_outputs:
            try:
                call_on(
                    receiver,
                    "rm -f %s" % shlex.quote(dst),
                    timeout=120,
                )
            except Exception:
                pass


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


def remote_out_dir(phase):
    return "%s/out-%s" % (REMOTE_DIR, phase or "all")


def remote_main(args):
    global CFG, CONTROL_HOST, HOSTS
    CFG = load_merged_config(args.config)
    CONTROL_HOST = CFG.get("control_host") or list(CFG["hosts"].keys())[0]
    HOSTS = list(CFG["hosts"].keys())
    cases = filter_cases(CFG["cases"], args, CFG)
    if not cases:
        print("no matching cases", file=sys.stderr)
        return 2
    if args.out_dir:
        out_dir = Path(args.out_dir)
    else:
        out_dir = Path(remote_out_dir(args.phase))
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "logs").mkdir(exist_ok=True)

    phases = phase_order(cases)
    measured_runs = sum(
        len(case["variants"]) * int(case.get("repeat", 3))
        for case in cases
        if not case.get("warmup")
    )
    write_csv([], out_dir / "results.csv")
    (out_dir / "results.jsonl").write_text("")
    started_at = now_iso()
    update_status(
        out_dir,
        "starting",
        started_at=started_at,
        output_dir=str(out_dir),
        control_host=CONTROL_HOST,
        phase=args.phase or "all",
        total_runs=measured_runs,
    )
    rows = []
    try:
        prepare(cases, out_dir)
        for phase in phases:
            schedule = expand_phase_schedule(cases, phase)
            for item in schedule:
                case = item["case"]
                variant = item["variant"]
                run_index = item["run"]
                is_warmup = item["warmup"]
                update_status(
                    out_dir,
                    "warmup" if is_warmup else "running",
                    started_at=started_at,
                    phase=phase,
                    current_case=case["name"],
                    current_variant=variant,
                    current_run=run_index,
                    completed_rows=len(rows),
                    total_runs=measured_runs,
                )
                try:
                    row = run_case(case, variant, run_index, out_dir, args)
                except Exception as error:
                    row = base_row(case, variant, run_index)
                    row["note"] = append_note(
                        row["note"], "runner error: %s" % error
                    )
                    with (out_dir / "errors.log").open("a") as handle:
                        handle.write(
                            "case=%s variant=%s run=%s\n%s\n"
                            % (
                                case["name"],
                                variant,
                                run_index,
                                traceback.format_exc(),
                            )
                        )
                    print(
                        "ERROR %s variant=%s run=%s: %s"
                        % (case["name"], variant, run_index, error),
                        flush=True,
                    )
                prefix = "WARMUP" if is_warmup else ""
                print(
                    "%s %s variant=%s run=%s: %s MiB/s rc=%s size_ok=%s "
                    "sha_ok=%s completed=%s"
                    % (
                        prefix,
                        row["case"],
                        row["variant"],
                        row["run"],
                        row["mib_s"] if row["mib_s"] != "" else "-",
                        row["rc"],
                        row["size_ok"],
                        row["sha_ok"],
                        row["completed_ok"],
                    ),
                    flush=True,
                )
                if is_warmup:
                    if row["rc"] != 0 or not row["size_ok"]:
                        raise RuntimeError("warm-up failed: %r" % row)
                else:
                    rows.append(row)
                    write_csv(rows, out_dir / "results.csv")
                    with (out_dir / "results.jsonl").open("a") as handle:
                        handle.write(json.dumps(row) + "\n")
        update_status(
            out_dir,
            "finished",
            started_at=started_at,
            phase=args.phase or "all",
            completed_rows=len(rows),
            total_runs=measured_runs,
            finished_at=now_iso(),
        )
        return 0
    except Exception as error:
        update_status(
            out_dir,
            "failed",
            started_at=started_at,
            phase=args.phase or "all",
            completed_rows=len(rows),
            total_runs=measured_runs,
            error=str(error),
            traceback=traceback.format_exc(),
        )
        raise
    finally:
        restore_all()


def require_phase(args, action):
    if not args.phase:
        raise SystemExit("%s requires --phase main|regression" % action)


def local_dry_run(args):
    cfg = load_merged_config(args.config)
    cases = filter_cases(cfg["cases"], args, cfg)
    if not cases:
        print("no matching cases", file=sys.stderr)
        return 2
    phases = phase_order(cases)
    index = 0
    warmup_count = 0
    measured_count = 0
    for phase in phases:
        print("phase %s:" % phase, flush=True)
        for item in expand_phase_schedule(cases, phase):
            index += 1
            case = item["case"]
            variant = item["variant"]
            run_index = item["run"]
            if item["warmup"]:
                kind = "warmup"
                warmup_count += 1
            else:
                kind = "measured"
                measured_count += 1
            connections = int(case.get("connections", 1))
            streams = int(case.get("streams", cfg.get("streams", 8)))
            total_buffer = int(
                case.get("total_udp_buffer_mib", cfg.get("total_udp_buffer_mib", 64))
            )
            per_socket = total_buffer // connections
            receiver = other_host(case["sender"], list(cfg["hosts"].keys()))
            print(
                "  %03d %s %s variant=%s run=%s %s->%s N=%s streams=%s "
                "per_socket=%sMiB size=%sMiB delay=%sms loss=%s%% rate=%s cc=%s"
                % (
                    index,
                    kind,
                    case["name"],
                    variant,
                    run_index,
                    case["sender"],
                    receiver,
                    connections,
                    streams,
                    per_socket,
                    case["size_mib"],
                    case["delay_ms"],
                    case["loss_pct"],
                    case.get("rate") or "unlimited",
                    case.get("cc", "bbr"),
                ),
                flush=True,
            )
    print(
        "total: measured=%s warmup=%s" % (measured_count, warmup_count),
        flush=True,
    )
    return 0


def local_launch(args):
    require_phase(args, "--launch")
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    script_text = Path(__file__).read_text()
    merged_text = json.dumps(cfg, indent=2)
    out_dir = remote_out_dir(args.phase)
    local_ssh(target, "mkdir -p %s" % shlex.quote(REMOTE_DIR), timeout=60, check=True)
    local_ssh(
        target,
        "cat > %s" % shlex.quote(REMOTE_DIR + "/run_m9_w2_p6.py"),
        timeout=60,
        input_data=script_text,
        check=True,
    )
    local_ssh(
        target,
        "cat > %s" % shlex.quote(REMOTE_DIR + "/config.json"),
        timeout=60,
        input_data=merged_text,
        check=True,
    )
    filters = ["--phase", shlex.quote(args.phase)]
    if args.variants:
        filters.extend(["--variants", shlex.quote(args.variants)])
    if args.cells:
        filters.extend(["--cells", shlex.quote(args.cells)])
    filter_text = " ".join(filters)
    launch = (
        "cd %s && rm -f run.pid run.log && rm -rf %s && mkdir -p %s; "
        "(if command -v setsid >/dev/null 2>&1; then "
        "nohup setsid /usr/bin/python run_m9_w2_p6.py --remote-exec "
        "--config config.json --out-dir %s %s "
        "> run.log 2>&1 < /dev/null & "
        "else "
        "nohup /usr/bin/python run_m9_w2_p6.py --remote-exec "
        "--config config.json --out-dir %s %s "
        "> run.log 2>&1 < /dev/null & "
        "fi; echo $! > run.pid); cat run.pid"
        % (
            shlex.quote(REMOTE_DIR),
            shlex.quote(out_dir),
            shlex.quote(out_dir),
            shlex.quote(out_dir),
            filter_text,
            shlex.quote(out_dir),
            filter_text,
        )
    )
    result = local_ssh(target, launch, timeout=60, check=True)
    pid = result.stdout.strip().splitlines()[-1] if result.stdout.strip() else ""
    print("launched remote queue pid=%s dir=%s out=%s" % (pid, REMOTE_DIR, out_dir))
    return 0


def local_status(args):
    require_phase(args, "--status")
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    out_dir = remote_out_dir(args.phase)
    command = (
        "if [ -f %s ]; then cat %s; else echo '{\"state\":\"no-status\"}'; fi; "
        "echo '--- log tail ---'; tail -n %s %s 2>/dev/null || true"
        % (
            shlex.quote(out_dir + "/status.json"),
            shlex.quote(out_dir + "/status.json"),
            int(args.tail),
            shlex.quote(REMOTE_DIR + "/run.log"),
        )
    )
    result = local_ssh(target, command, timeout=60)
    print(result.stdout)
    return 0


def local_fetch(args):
    require_phase(args, "--fetch")
    cfg = load_merged_config(args.config)
    control = cfg.get("control_host") or list(cfg["hosts"].keys())[0]
    target = cfg["hosts"][control]["ssh"]
    out_dir = remote_out_dir(args.phase)
    command = "tar -C %s -czf - ." % shlex.quote(out_dir)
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
    print("fetched %s -> %s" % (out_dir, dest))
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
    parser.add_argument("--out-dir", default="")
    parser.add_argument("--phase", default="", choices=["", "main", "regression"])
    parser.add_argument("--variants", default="")
    parser.add_argument("--cells", default="")
    parser.add_argument("--timeout", type=float, default=1800.0)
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
