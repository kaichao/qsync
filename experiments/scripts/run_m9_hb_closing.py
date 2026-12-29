#!/usr/bin/env python3
"""10GE v0.9.0 closing checks: SSH/SOCKS5 data paths and iptables firewall.

Archived from the 2026-12-26 closing run. SSH tunnel detection accepts both the
old info message and the release log field data_path=Ssh.
"""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import re
import shlex
import signal
import socket
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

SUMMARY_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
ANSI_RE = re.compile(r"\x1b\[[0-9;]*m")
PROGRESS_RE = re.compile(r"qsync:\s+(\d+(?:\.\d+)?)%")

CFG = {}
QBIN = ""
RECV_SSH = ""
SENDER_IP = ""
WORKDIR = ""
SRC = ""
SRC_SIZE = 1 << 30
SRC_SHA = ""


def now_utc():
    return datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def ts_iso():
    return datetime.now(timezone.utc).isoformat()


def load_cfg(path):
    raw = json.loads(Path(path).read_text())
    if raw.get("_merged"):
        return raw
    cfg = {}
    if "base_config" in raw:
        base = Path(raw["base_config"])
        if not base.is_absolute():
            base = Path(path).resolve().parent / base
        cfg = dict(load_cfg(str(base)))
    for key, value in raw.items():
        if key != "base_config":
            cfg[key] = value
    cfg["_merged"] = True
    return cfg


def ssh_argv(argv):
    return [
        "ssh",
        "-o",
        "BatchMode=yes",
        "-o",
        "LogLevel=ERROR",
        RECV_SSH,
    ] + list(argv)


def ssh_run(argv, timeout=120):
    return subprocess.run(
        ssh_argv(argv),
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        universal_newlines=True,
        timeout=timeout,
    )


def ssh_check(argv, timeout=120):
    result = ssh_run(argv, timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(
            "remote command failed rc={}: {}\n{}".format(
                result.returncode, argv, (result.stdout + result.stderr)[-2000:]
            )
        )
    return result


def sha256_local(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        while True:
            block = handle.read(1 << 20)
            if not block:
                break
            digest.update(block)
    return digest.hexdigest()


def ensure_source(size_mib):
    global SRC, SRC_SIZE, SRC_SHA
    path = os.path.join(WORKDIR, "source-{}mib.bin".format(size_mib))
    expected = size_mib * 1024 * 1024
    os.makedirs(WORKDIR, exist_ok=True)
    if not (os.path.exists(path) and os.path.getsize(path) == expected):
        with open(os.devnull, "wb") as devnull:
            subprocess.run(
                [
                    "dd",
                    "if=/dev/urandom",
                    "of={}".format(path),
                    "bs=1M",
                    "count={}".format(size_mib),
                ],
                stdout=devnull,
                stderr=devnull,
                check=True,
                timeout=1800,
            )
    SRC = path
    SRC_SIZE = expected
    SRC_SHA = sha256_local(path)
    return path


def remote_size(path):
    result = ssh_run(["stat", "-c", "%s", path], timeout=60)
    text = result.stdout.strip()
    return int(text) if result.returncode == 0 and text.isdigit() else None


def remote_sha256(path):
    result = ssh_run(["sha256sum", path], timeout=300)
    if result.returncode != 0:
        return ""
    for token in result.stdout.split():
        if len(token) == 64 and all(c in "0123456789abcdefABCDEF" for c in token):
            return token.lower()
    return ""


def remote_exists(path):
    result = ssh_run(["test", "-f", path, "&& echo yes || echo no"], timeout=30)
    return result.stdout.strip() == "yes"


def remote_processes():
    result = ssh_run(["pgrep", "-af", "^" + QBIN], timeout=30)
    lines = []
    for line in result.stdout.splitlines():
        line = line.strip()
        if line and not line.startswith("bash -c") and "pgrep" not in line:
            lines.append(line)
    return lines


def wait_no_remote_processes(timeout=8.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        procs = remote_processes()
        if not procs:
            return []
        time.sleep(0.2)
    return remote_processes()


def clean_remote_dest(path):
    ssh_run(
        [
            "rm",
            "-f",
            path,
            path + ".qsync.part",
            path + ".qsync.meta",
        ],
        timeout=60,
    )


def sidecars(path):
    part = remote_exists(path + ".qsync.part")
    meta = remote_exists(path + ".qsync.meta")
    return part, meta


def qcmd(extra, dest, overwrite=True, port_range="41200-41200", src=None):
    source = src or SRC
    values = [
        QBIN,
        "send",
        source,
        "{}:{}".format(RECV_SSH, dest),
        "--remote-bin",
        QBIN,
        "--parallel",
        "8",
        "--protocol",
        "tcp",
        "--port-range",
        port_range,
    ]
    if overwrite:
        values.append("--overwrite")
    values.extend(extra)
    return values


def parse_summary(text):
    clean = ANSI_RE.sub("", text)
    match = SUMMARY_RE.search(clean)
    if not match:
        return None
    return {
        "sent_bytes": int(match.group(1)),
        "transfer_s": float(match.group(2)),
        "mib_s": float(match.group(3)),
        "chunks": int(match.group(4)),
        "resumed": int(match.group(5)),
    }


def verify_dest(dest, src_sha, expected_size):
    size = remote_size(dest)
    size_ok = size == expected_size
    sha = remote_sha256(dest) if size_ok else ""
    sha_ok = bool(sha) and sha == src_sha
    part, meta = sidecars(dest)
    return {
        "dest_size": size,
        "size_ok": size_ok,
        "sha_ok": sha_ok,
        "part_left": part,
        "meta_left": meta,
    }


def fill_row(row):
    base = {
        "test": "",
        "rc": "",
        "wall_s": "",
        "mib_s": "",
        "size_ok": "",
        "sha_ok": "",
        "resumed": "",
        "ok": "",
        "note": "",
        "log": "",
    }
    base.update(row)
    return base


def write_results(out_dir, rows, env, status):
    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    (out / "logs").mkdir(exist_ok=True)
    keys = [
        "test",
        "rc",
        "wall_s",
        "mib_s",
        "size_ok",
        "sha_ok",
        "resumed",
        "ok",
        "note",
        "log",
    ]
    with open(str(out / "results.csv"), "w", newline="") as handle:
        writer = csv.DictWriter(handle, fieldnames=keys)
        writer.writeheader()
        for row in rows:
            writer.writerow({key: row.get(key, "") for key in keys})
    with open(str(out / "results.jsonl"), "w") as handle:
        for row in rows:
            handle.write(json.dumps(row, sort_keys=True) + "\n")
    (out / "env.json").write_text(json.dumps(env, indent=2, sort_keys=True))
    (out / "status.json").write_text(json.dumps(status, indent=2, sort_keys=True))
    print(json.dumps(status, sort_keys=True), flush=True)


def run_send(
    out_dir,
    name,
    extra,
    dest,
    overwrite=True,
    port_range="41200-41200",
    timeout=900,
    expected_failure=False,
    src=None,
):
    log_dir = Path(out_dir) / "logs"
    log_dir.mkdir(parents=True, exist_ok=True)
    log_path = log_dir / (name + ".log")
    clean_remote_dest(dest)
    cmd = qcmd(extra, dest, overwrite=overwrite, port_range=port_range, src=src)
    start = time.monotonic()
    timed_out = False
    try:
        with open(str(log_path), "w") as log_handle:
            proc = subprocess.run(
                cmd,
                stdout=log_handle,
                stderr=subprocess.STDOUT,
                universal_newlines=True,
                timeout=timeout,
            )
        rc = proc.returncode
    except subprocess.TimeoutExpired:
        rc = 124
        timed_out = True
    wall = time.monotonic() - start
    time.sleep(0.3)
    log_text = log_path.read_text(errors="replace")
    summary = parse_summary(log_text)
    dest_exists = remote_exists(dest)
    check = verify_dest(dest, SRC_SHA, SRC_SIZE) if dest_exists else {
        "dest_size": None,
        "size_ok": False,
        "sha_ok": False,
        "part_left": remote_exists(dest + ".qsync.part"),
        "meta_left": remote_exists(dest + ".qsync.meta"),
    }
    mib_s = summary["mib_s"] if summary else ""
    resumed = summary["resumed"] if summary else ""
    if expected_failure:
        ok = rc != 0 and not timed_out and not dest_exists
        note = "expected failure rc={} timed_out={}".format(rc, timed_out)
        if "timed out" in log_text.lower() or "timeout" in log_text.lower():
            note += "; timeout error observed"
    else:
        ok = rc == 0 and check["size_ok"] and check["sha_ok"] and not check["part_left"] and not check["meta_left"]
        note = ""
        if not ok:
            note = "check failed: {}".format(json.dumps(check, sort_keys=True))
    return fill_row(
        {
            "test": name,
            "rc": rc,
            "wall_s": round(wall, 3),
            "mib_s": mib_s,
            "size_ok": check["size_ok"],
            "sha_ok": check["sha_ok"],
            "resumed": resumed,
            "ok": ok,
            "note": note,
            "log": str(log_path),
            "_cmd": cmd,
            "_dest": dest,
            "_dest_exists": dest_exists,
            "_check": check,
            "_summary": summary,
            "_timed_out": timed_out,
        }
    )


def start_socks5_proxy(log_dir):
    log_path = log_dir / "socks5-proxy.log"
    log_handle = open(str(log_path), "w")
    cmd = [
        "ssh",
        "-N",
        "-o",
        "BatchMode=yes",
        "-o",
        "ExitOnForwardFailure=yes",
        "-o",
        "ServerAliveInterval=15",
        "-o",
        "LogLevel=ERROR",
        "-D",
        "127.0.0.1:1080",
        RECV_SSH,
    ]
    proc = subprocess.Popen(
        cmd, stdout=log_handle, stderr=subprocess.STDOUT, universal_newlines=True
    )
    deadline = time.monotonic() + 15
    ready = False
    while time.monotonic() < deadline:
        if proc.poll() is not None:
            break
        try:
            sock = socket.create_connection(("127.0.0.1", 1080), timeout=0.5)
            sock.close()
            ready = True
            break
        except OSError:
            time.sleep(0.1)
    if not ready:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
        log_handle.close()
        raise RuntimeError("SOCKS5 proxy did not start: {}".format(log_path))
    return proc, log_handle, log_path


def stop_proxy(proc, log_handle):
    if proc is not None and proc.poll() is None:
        proc.terminate()
        try:
            proc.wait(timeout=5)
        except Exception:
            proc.kill()
            try:
                proc.wait(timeout=5)
            except Exception:
                pass
    if log_handle is not None:
        log_handle.close()


def wait_proxy_closed(timeout=5.0):
    deadline = time.monotonic() + timeout
    while time.monotonic() < deadline:
        try:
            sock = socket.create_connection(("127.0.0.1", 1080), timeout=0.3)
            sock.close()
            time.sleep(0.1)
        except OSError:
            return True
    return False


def kill_resume_socks5(out_dir):
    log_dir = Path(out_dir) / "logs"
    log_dir.mkdir(exist_ok=True)
    dest = os.path.join(WORKDIR, "close-socks5-resume.bin")
    extra = ["--data-path", "socks5", "--socks5", "127.0.0.1:1080"]
    killed_pct = None
    kill_rc = None
    kill_log = log_dir / "socks5-kill-resume-kill.log"
    used_src = SRC
    used_sha = SRC_SHA
    used_size = SRC_SIZE
    clean_remote_dest(dest)
    cmd_kill = qcmd(extra, dest, overwrite=True, src=used_src)
    start = time.monotonic()
    with open(str(kill_log), "w") as handle:
        proc = subprocess.Popen(
            cmd_kill,
            stdout=handle,
            stderr=subprocess.STDOUT,
            universal_newlines=True,
        )
        while time.monotonic() - start < 30:
            if proc.poll() is not None:
                break
            text = kill_log.read_text(errors="replace")
            match = PROGRESS_RE.search(text)
            if match:
                killed_pct = match.group(0)
                proc.kill()
                break
            time.sleep(0.02)
        if proc.poll() is None:
            try:
                kill_rc = proc.wait(timeout=5)
            except Exception:
                proc.kill()
                kill_rc = proc.wait(timeout=5)
        else:
            kill_rc = proc.returncode
    if killed_pct is None:
        # Transfer completed (or failed) before any progress line was seen.
        return fill_row(
            {
                "test": "socks5-kill-resume-1gib",
                "rc": kill_rc,
                "wall_s": round(time.monotonic() - start, 3),
                "ok": False,
                "note": "did not kill during transfer; progress line not observed",
                "log": str(kill_log),
                "_cmd": cmd_kill,
                "_dest": dest,
                "_check": {},
                "_summary": None,
                "_dest_exists": remote_exists(dest),
                "_timed_out": False,
            }
        )
    time.sleep(1.0)
    procs_after_kill = wait_no_remote_processes(timeout=8.0)
    part_before, meta_before = sidecars(dest)
    resume_log = log_dir / "socks5-kill-resume-resume.log"
    cmd_resume = qcmd(extra, dest, overwrite=False, src=used_src)
    rstart = time.monotonic()
    with open(str(resume_log), "w") as handle:
        proc2 = subprocess.run(
            cmd_resume,
            stdout=handle,
            stderr=subprocess.STDOUT,
            universal_newlines=True,
            timeout=900,
        )
    rwall = time.monotonic() - rstart
    time.sleep(0.3)
    text = resume_log.read_text(errors="replace")
    summary = parse_summary(text)
    check = verify_dest(dest, used_sha, used_size)
    ok = (
        proc2.returncode == 0
        and check["size_ok"]
        and check["sha_ok"]
        and not check["part_left"]
        and not check["meta_left"]
        and summary is not None
        and summary["resumed"] > 0
    )
    note = "killed_at={} kill_rc={} part_before={} meta_before={} remote_procs_after_kill={}".format(
        killed_pct, kill_rc, part_before, meta_before, len(procs_after_kill)
    )
    if not ok:
        note += " resume_not_clean"
    return fill_row(
        {
            "test": "socks5-kill-resume-1gib",
            "rc": proc2.returncode,
            "wall_s": round(rwall, 3),
            "mib_s": summary["mib_s"] if summary else "",
            "size_ok": check["size_ok"],
            "sha_ok": check["sha_ok"],
            "resumed": summary["resumed"] if summary else "",
            "ok": ok,
            "note": note,
            "log": str(resume_log),
            "_cmd": cmd_resume,
            "_dest": dest,
            "_check": check,
            "_summary": summary,
            "_dest_exists": remote_exists(dest),
            "_kill_log": str(kill_log),
            "_killed_at": killed_pct,
            "_kill_rc": kill_rc,
            "_part_before": part_before,
            "_meta_before": meta_before,
            "_procs_after_kill": procs_after_kill,
        }
    )


def stage_data_paths(out_dir, cfg):
    global SRC, SRC_SIZE, SRC_SHA
    ensure_source(1024)
    env = {
        "qsync_bin": QBIN,
        "qsync_sha256": sha256_local(QBIN) if os.path.exists(QBIN) else "",
        "receiver": RECV_SSH,
        "source": SRC,
        "source_size": SRC_SIZE,
        "source_sha256": SRC_SHA,
        "workdir": WORKDIR,
    }
    rows = []
    recv_dir = WORKDIR
    dest_ssh = os.path.join(recv_dir, "close-ssh.bin")
    row = run_send(
        out_dir,
        "ssh-explicit-1gib",
        ["--data-path", "ssh"],
        dest_ssh,
    )
    log_text = Path(row["log"]).read_text(errors="replace")
    clean_log = ANSI_RE.sub("", log_text)
    row["note"] = "ssh_tunnel_detected={}".format(
        "started SSH data tunnel" in clean_log or "data_path=Ssh" in clean_log
    )
    rows.append(row)

    proxy_proc = None
    proxy_log_handle = None
    try:
        proxy_proc, proxy_log_handle, proxy_log = start_socks5_proxy(
            Path(out_dir) / "logs"
        )
        env["socks5_proxy"] = "ssh -N -D 127.0.0.1:1080"
        dest_socks = os.path.join(recv_dir, "close-socks5.bin")
        row = run_send(
            out_dir,
            "socks5-transfer-1gib",
            ["--data-path", "socks5", "--socks5", "127.0.0.1:1080"],
            dest_socks,
        )
        rows.append(row)
        resume_row = kill_resume_socks5(out_dir)
        rows.append(resume_row)
        stop_proxy(proxy_proc, proxy_log_handle)
        proxy_proc = None
        proxy_log_handle = None
        proxy_closed = wait_proxy_closed(timeout=5.0)
    finally:
        stop_proxy(proxy_proc, proxy_log_handle)
    env["proxy_closed"] = proxy_closed if "proxy_closed" in locals() else False
    # Cleanup remote destinations and stale processes.
    for dest in [dest_ssh, os.path.join(recv_dir, "close-socks5.bin"), os.path.join(recv_dir, "close-socks5-resume.bin")]:
        clean_remote_dest(dest)
    time.sleep(0.5)
    env["remote_procs_after_stage"] = wait_no_remote_processes(timeout=5.0)
    status = {
        "stage": "data-paths",
        "state": "finished",
        "finished_at": ts_iso(),
        "tests": len(rows),
        "ok": sum(1 for r in rows if r["ok"]),
    }
    write_results(out_dir, rows, env, status)


def write_fw_state(path, text):
    Path(path).write_text(text)


def stage_firewall(out_dir, cfg):
    global SRC, SRC_SIZE, SRC_SHA
    ensure_source(1024)
    out = Path(out_dir)
    out.mkdir(parents=True, exist_ok=True)
    (out / "logs").mkdir(exist_ok=True)
    env = {
        "qsync_bin": QBIN,
        "qsync_sha256": sha256_local(QBIN),
        "receiver": RECV_SSH,
        "source": SRC,
        "source_size": SRC_SIZE,
        "source_sha256": SRC_SHA,
        "sender_ip": SENDER_IP,
        "firewall_rule": {
            "host": RECV_SSH,
            "chain": "INPUT",
            "spec": [
                "-s",
                SENDER_IP,
                "-p",
                "tcp",
                "--dport",
                "41011:41020",
                "-j",
                "DROP",
            ],
            "blocked_range": "41011-41020",
            "allowed_range": "41200-41200",
        },
    }
    before = ssh_check(["iptables", "-S", "INPUT"], timeout=30).stdout
    # Record firewalld state if available.
    try:
        fw_state = ssh_run(["firewall-cmd", "--state"], timeout=30)
        env["firewalld_state"] = (fw_state.stdout + fw_state.stderr).strip()
    except Exception as exc:
        env["firewalld_state"] = "error: {}".format(exc)
    write_fw_state(str(out / "logs" / "iptables-before.txt"), before)
    rule_spec = [
        "-s",
        SENDER_IP,
        "-p",
        "tcp",
        "--dport",
        "41011:41020",
        "-j",
        "DROP",
    ]
    rows = []
    inserted = False
    active = ""
    restored = False
    try:
        ssh_check(["iptables", "-I", "INPUT", "1"] + rule_spec, timeout=30)
        inserted = True
        active = ssh_check(["iptables", "-S", "INPUT"], timeout=30).stdout
        write_fw_state(str(out / "logs" / "iptables-active.txt"), active)
        if SENDER_IP not in active or "41011:41020" not in active or "DROP" not in active:
            raise RuntimeError("iptables rule not found in active rules")

        # 1) direct on blocked range must fail cleanly
        dest_block = os.path.join(WORKDIR, "close-fw-block.bin")
        row_block = run_send(
            out_dir,
            "firewall-direct-blocked",
            ["--data-path", "direct", "--connect-timeout", "3s"],
            dest_block,
            port_range="41011-41020",
            timeout=180,
            expected_failure=True,
        )
        time.sleep(1.0)
        row_block["note"] += "; dest_exists={}; remote_procs={}".format(
            row_block.get("_dest_exists"), len(wait_no_remote_processes(timeout=5.0))
        )
        clean_remote_dest(dest_block)
        rows.append(row_block)

        # 2) auto on blocked range must fall back to SSH tunnel and succeed
        dest_auto = os.path.join(WORKDIR, "close-fw-auto.bin")
        row_auto = run_send(
            out_dir,
            "firewall-auto-fallback",
            ["--data-path", "auto", "--connect-timeout", "3s"],
            dest_auto,
            port_range="41011-41020",
            timeout=300,
        )
        auto_text = ANSI_RE.sub("", Path(row_auto["log"]).read_text(errors="replace"))
        fallback = "falling back to SSH data tunnel" in auto_text
        row_auto["ok"] = bool(row_auto["ok"] and fallback)
        row_auto["note"] = "fallback_detected={}".format(fallback)
        clean_remote_dest(dest_auto)
        rows.append(row_auto)

        # 3) direct on allowed port range succeeds while blocked range stays dropped
        dest_allow = os.path.join(WORKDIR, "close-fw-allowed.bin")
        row_allow = run_send(
            out_dir,
            "firewall-direct-allowed",
            ["--data-path", "direct", "--connect-timeout", "3s"],
            dest_allow,
            port_range="41200-41200",
            timeout=180,
        )
        clean_remote_dest(dest_allow)
        rows.append(row_allow)
    finally:
        if inserted:
            ssh_run(["iptables", "-D", "INPUT"] + rule_spec, timeout=30)
            after = ssh_check(["iptables", "-S", "INPUT"], timeout=30).stdout
            if after.strip() != before.strip():
                # Fallback: remove the inserted rule by line number if still present.
                ssh_run(["iptables", "-D", "INPUT", "1"], timeout=30)
                after = ssh_check(["iptables", "-S", "INPUT"], timeout=30).stdout
            write_fw_state(str(out / "logs" / "iptables-after.txt"), after)
            restored = after.strip() == before.strip()
        else:
            write_fw_state(str(out / "logs" / "iptables-after.txt"), before)
            restored = True
    env["iptables_restored"] = restored
    env["iptables_active_text"] = active.strip()
    env["remote_procs_after_stage"] = wait_no_remote_processes(timeout=5.0)
    status = {
        "stage": "firewall",
        "state": "finished",
        "finished_at": ts_iso(),
        "tests": len(rows),
        "ok": sum(1 for r in rows if r["ok"]),
        "iptables_restored": restored,
    }
    write_results(out_dir, rows, env, status)
    if not restored:
        raise RuntimeError("iptables INPUT chain was not restored to baseline")


def main():
    global CFG, QBIN, RECV_SSH, SENDER_IP, WORKDIR, SRC, SRC_SIZE, SRC_SHA
    parser = argparse.ArgumentParser()
    parser.add_argument("--stage", choices=["data-paths", "firewall"], required=True)
    parser.add_argument("--config", required=True)
    parser.add_argument("--out-dir", required=True)
    args = parser.parse_args()
    CFG = load_cfg(args.config)
    QBIN = CFG["qsync_bin"]
    RECV_SSH = CFG["hosts"]["r02"]["ssh"]
    SENDER_IP = CFG["hosts"]["r01"]["ip"]
    WORKDIR = CFG["workdir"]
    out_dir = Path(args.out_dir)
    out_dir.mkdir(parents=True, exist_ok=True)
    (out_dir / "status.json").write_text(
        json.dumps(
            {
                "stage": args.stage,
                "state": "starting",
                "started_at": ts_iso(),
            },
            indent=2,
            sort_keys=True,
        )
    )
    if args.stage == "data-paths":
        stage_data_paths(args.out_dir, CFG)
    else:
        stage_firewall(args.out_dir, CFG)


if __name__ == "__main__":
    main()
