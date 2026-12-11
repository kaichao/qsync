#!/usr/bin/env python3
"""Run reproducible M3 kill -9 / resume experiments in Docker."""

from __future__ import annotations

import argparse
import csv
import hashlib
import json
import os
import platform
import shutil
import socket
import subprocess
import sys
from datetime import datetime, timezone
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parents[2]

def parse_size(value: str) -> int:
    text = str(value).strip().upper()
    multipliers = {
        "TIB": 1024**4,
        "GIB": 1024**3,
        "MIB": 1024**2,
        "KIB": 1024,
        "TB": 1000**4,
        "GB": 1000**3,
        "MB": 1000**2,
        "KB": 1000,
        "T": 1024**4,
        "G": 1024**3,
        "M": 1024**2,
        "K": 1024,
        "B": 1,
    }
    for suffix, multiplier in multipliers.items():
        if text.endswith(suffix):
            return int(text[: -len(suffix)].strip()) * multiplier
    return int(text)


def run_command(
    command: list[str], timeout: float
) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        command,
        cwd=ROOT,
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        timeout=timeout,
    )


def docker_version() -> str:
    result = subprocess.run(
        ["docker", "version", "--format", "{{.Server.Version}}"],
        text=True,
        stdout=subprocess.PIPE,
        stderr=subprocess.DEVNULL,
        check=False,
    )
    return result.stdout.strip() or "unknown"


def file_sha256(path: Path) -> str:
    digest = hashlib.sha256()
    with path.open("rb") as handle:
        while block := handle.read(1024 * 1024):
            digest.update(block)
    return digest.hexdigest()


def config_label(path: Path) -> str:
    try:
        return str(path.relative_to(ROOT))
    except ValueError:
        return str(path)


def build_image(image: str) -> None:
    command = [
        "docker",
        "build",
        "--target",
        "m3-runtime",
        "-t",
        image,
    ]
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"):
        value = os.environ.get(name)
        if value:
            command.extend(["--build-arg", f"{name}={value}"])
    command.append(".")
    print("+", " ".join(command))
    subprocess.run(command, cwd=ROOT, check=True)


def run_label(percent: int, repeat: int) -> str:
    return f"crash{percent:02d}-r{repeat}"


def run_one(
    config: dict,
    source: Path,
    percent: int,
    repeat: int,
    timeout: float,
) -> dict:
    source_parent = source.parent.resolve()
    source_name = source.name
    command = [
        "docker",
        "run",
        "--rm",
        "--tmpfs",
        f"/out:rw,size={config['tmpfs_mb']}m",
        "-v",
        f"{source_parent}:/data:ro",
        config["image"],
        "local",
        "--file",
        f"/data/{source_name}",
        "--out",
        "/out/out.bin",
        "--connections",
        str(config["connections"]),
        "--chunk-size",
        str(config["chunk_size"]),
        "--checkpoint-bytes",
        str(config["checkpoint_bytes"]),
        "--checkpoint-interval-ms",
        str(config["checkpoint_interval_ms"]),
        "--inflight",
        str(config["inflight"]),
        "--crash-at-percent",
        str(percent),
    ]
    started = datetime.now(timezone.utc)
    try:
        result = run_command(command, timeout)
        timed_out = False
    except subprocess.TimeoutExpired as error:
        result = subprocess.CompletedProcess(
            command,
            returncode=124,
            stdout=error.stdout or "",
            stderr=error.stderr or "timeout",
        )
        timed_out = True

    payload = None
    parse_error = None
    for line in reversed(result.stdout.splitlines()):
        line = line.strip()
        if not line.startswith("{"):
            continue
        try:
            payload = json.loads(line)
            break
        except json.JSONDecodeError as error:
            parse_error = str(error)

    return {
        "label": run_label(percent, repeat),
        "percent": percent,
        "repeat": repeat,
        "started": started.isoformat(),
        "command": command,
        "returncode": result.returncode,
        "timed_out": timed_out,
        "parse_error": parse_error,
        "stderr_tail": result.stderr[-2000:],
        "payload": payload,
    }


def extract_row(entry: dict, size: int) -> dict:
    payload = entry.get("payload") or {}
    crash = payload.get("crash") or {}
    sender = payload.get("sender") or {}
    receiver = payload.get("receiver") or {}
    committed_bytes = crash.get("committed_bytes")
    resent_bytes = sender.get("bytes")
    remaining_bytes = None
    retransmit_ratio = None
    if isinstance(committed_bytes, int):
        remaining_bytes = max(size - committed_bytes, 0)
        if remaining_bytes and isinstance(resent_bytes, int):
            retransmit_ratio = resent_bytes / remaining_bytes
    return {
        "label": entry["label"],
        "percent": entry["percent"],
        "repeat": entry["repeat"],
        "returncode": entry["returncode"],
        "success": entry["returncode"] == 0 and payload is not None,
        "wall_ms": payload.get("wall_ms"),
        "size": size,
        "committed_chunks": crash.get("committed_chunks"),
        "committed_bytes": committed_bytes,
        "remaining_bytes": remaining_bytes,
        "resumed_chunks": sender.get("resumed_chunks"),
        "resumed_bytes": sender.get("resumed_bytes"),
        "resent_bytes": resent_bytes,
        "retransmit_ratio": retransmit_ratio,
        "receiver_bytes": receiver.get("bytes"),
        "checkpoints": receiver.get("checkpoints"),
        "duplicate_bytes": receiver.get("duplicate_bytes"),
        "output_size_ok": payload.get("output_size_ok"),
        "sender_mib_s": (sender.get("throughput_mib_s") if sender else None),
        "receiver_mib_s": (receiver.get("throughput_mib_s") if receiver else None),
        "crash_window_bound": None,
    }


def summarize(rows: list[dict], config: dict, size: int) -> dict:
    chunk_size = parse_size(config["chunk_size"])
    checkpoint_bytes = parse_size(config["checkpoint_bytes"])
    crash_checkpoint = min(
        checkpoint_bytes,
        max(parse_size("1MiB"), size // 32),
    )
    window_bound = (
        crash_checkpoint
        + config["connections"] * config["inflight"] * chunk_size
    )
    for row in rows:
        row["crash_window_bound"] = window_bound

    summary = {
        "size": size,
        "chunk_size": chunk_size,
        "checkpoint_bytes": checkpoint_bytes,
        "crash_checkpoint_bytes": crash_checkpoint,
        "crash_window_bound": window_bound,
        "by_percent": {},
    }
    for percent in config["crash_percents"]:
        group = [row for row in rows if row["percent"] == percent and row["success"]]
        all_group = [row for row in rows if row["percent"] == percent]
        entry = {
            "runs": len(group),
            "attempts": len(all_group),
            "all_success": len(group) == len(all_group) and len(all_group) > 0,
        }
        for field in (
            "committed_chunks",
            "committed_bytes",
            "remaining_bytes",
            "resumed_chunks",
            "resumed_bytes",
            "resent_bytes",
            "receiver_bytes",
            "checkpoints",
            "duplicate_bytes",
            "wall_ms",
            "sender_mib_s",
            "receiver_mib_s",
            "retransmit_ratio",
        ):
            values = [row[field] for row in group if row[field] is not None]
            if values:
                entry[field] = {
                    "median": median(values),
                    "min": min(values),
                    "max": max(values),
                }
        summary["by_percent"][str(percent)] = entry
    return summary


def write_outputs(
    result_dir: Path,
    config_path: Path,
    config: dict,
    rows: list[dict],
    raw: list[dict],
    summary: dict,
) -> None:
    result_dir.mkdir(parents=True, exist_ok=True)
    meta = {
        "date_utc": datetime.now(timezone.utc).isoformat(),
        "config": config_label(config_path),
        "config_values": config,
        "image": config["image"],
        "docker_server": docker_version(),
        "host": socket.gethostname(),
        "platform": platform.platform(),
        "source": config["source"],
        "source_size": (ROOT / config["source"]).stat().st_size,
        "source_sha256": file_sha256(ROOT / config["source"]),
    }
    (result_dir / "meta.json").write_text(
        json.dumps(meta, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    (result_dir / "summary.json").write_text(
        json.dumps(summary, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )

    with (result_dir / "raw.jsonl").open("w", encoding="utf-8") as handle:
        for entry in raw:
            handle.write(json.dumps(entry, sort_keys=True) + "\n")

    fields = [
        "label",
        "percent",
        "repeat",
        "returncode",
        "success",
        "wall_ms",
        "size",
        "committed_chunks",
        "committed_bytes",
        "remaining_bytes",
        "resumed_chunks",
        "resumed_bytes",
        "resent_bytes",
        "retransmit_ratio",
        "receiver_bytes",
        "checkpoints",
        "duplicate_bytes",
        "output_size_ok",
        "sender_mib_s",
        "receiver_mib_s",
        "crash_window_bound",
    ]
    with (result_dir / "runs.csv").open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        for row in rows:
            writer.writerow({field: row.get(field) for field in fields})


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--timeout", type=float, default=300.0)
    args = parser.parse_args()

    config_path = args.config
    if not config_path.is_absolute():
        config_path = ROOT / config_path
    config = json.loads(config_path.read_text(encoding="utf-8"))
    source = (ROOT / config["source"]).resolve()
    if not source.is_file():
        raise SystemExit(f"source not found: {source}")
    if not shutil.which("docker"):
        raise SystemExit("docker is required")

    size = source.stat().st_size

    if not args.skip_build:
        build_image(config["image"])

    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    result_dir = ROOT / "experiments" / "results" / f"m3-resume-{timestamp}"
    result_dir.mkdir(parents=True, exist_ok=True)
    print(f"result dir: {result_dir.relative_to(ROOT)}")

    raw: list[dict] = []
    rows: list[dict] = []
    total = config["repeats"] * len(config["crash_percents"])
    completed = 0

    for warmup_index in range(config.get("warmup", 0)):
        for percent in config["crash_percents"]:
            print(f"warmup {warmup_index + 1}: crash {percent}%")
            run_one(config, source, percent, -1 - warmup_index, args.timeout)

    for repeat in range(config["repeats"]):
        for percent in config["crash_percents"]:
            completed += 1
            print(f"[{completed}/{total}] crash {percent}% repeat {repeat}", flush=True)
            entry = run_one(config, source, percent, repeat, args.timeout)
            raw.append(entry)
            row = extract_row(entry, size)
            rows.append(row)
            if not row["success"]:
                print(
                    f"  failed: rc={entry['returncode']} stderr={entry['stderr_tail'][:200]}",
                    file=sys.stderr,
                )

    summary = summarize(rows, config, size)
    write_outputs(result_dir, config_path, config, rows, raw, summary)

    print()
    print(
        "percent  committed_chunks  committed_bytes  resent_bytes  "
        "resumed_chunks  retransmit_ratio  checkpoints  success"
    )
    for percent in config["crash_percents"]:
        entry = summary["by_percent"][str(percent)]
        committed = entry.get("committed_chunks", {}).get("median", 0)
        committed_bytes = entry.get("committed_bytes", {}).get("median", 0)
        resent = entry.get("resent_bytes", {}).get("median", 0)
        resumed = entry.get("resumed_chunks", {}).get("median", 0)
        ratio = entry.get("retransmit_ratio", {}).get("median", 0)
        checkpoints = entry.get("checkpoints", {}).get("median", 0)
        print(
            f"{percent:7d}  {committed:16.0f}  {committed_bytes:15.0f}  "
            f"{resent:12.0f}  {resumed:14.0f}  {ratio:16.3f}  "
            f"{checkpoints:11.0f}  {entry['all_success']}"
        )
    print(f"\nwrote {result_dir.relative_to(ROOT)}")
    return 0 if all(row["success"] for row in rows) else 1


if __name__ == "__main__":
    raise SystemExit(main())
