#!/usr/bin/env python3
"""Run the M1 TCP prototype across a parameter grid and record raw results."""

from __future__ import annotations

import argparse
import csv
import json
import os
import platform
import shutil
import statistics
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]


def run(cmd: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(cmd, cwd=ROOT, text=True, capture_output=True)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "config",
        nargs="?",
        default=str(ROOT / "experiments/configs/m1-connections.json"),
        help="JSON config path",
    )
    parser.add_argument("--repeats", type=int, default=None)
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--runner", choices=["auto", "cargo", "docker"], default=None)
    parser.add_argument("--docker-image", default=None)
    args = parser.parse_args()

    config_path = Path(args.config)
    if not config_path.is_absolute():
        config_path = ROOT / config_path
    config = json.loads(config_path.read_text())
    source = Path(config["file"])
    if not source.is_absolute():
        source = ROOT / source
    source = source.resolve()

    if not source.exists():
        print(
            f"source file missing: {source}\n"
            f"generate it with: ./scripts/gen-testdata.sh 1G {config['file']}",
            file=sys.stderr,
        )
        return 2

    runner = args.runner or config.get("runner", "auto")
    docker_image = args.docker_image or config.get("docker_image", "qsync-m1:dev")
    has_cargo = shutil.which("cargo") is not None
    has_docker = shutil.which("docker") is not None

    if runner == "auto":
        runner = "cargo" if has_cargo else "docker" if has_docker else ""

    if runner == "cargo":
        if not has_cargo:
            print("cargo not found; use --runner docker", file=sys.stderr)
            return 2
        if not args.skip_build:
            build = run(
                ["cargo", "build", "--release", "-p", "qsync-prototypes", "--bin", "m1-tcp"]
            )
            if build.returncode != 0:
                print(build.stdout, end="", file=sys.stderr)
                print(build.stderr, end="", file=sys.stderr)
                return build.returncode
        binary = ROOT / "target/release/m1-tcp"
        if not binary.exists():
            print(f"binary missing: {binary}", file=sys.stderr)
            return 2
        command_prefix = [str(binary)]
        source_arg = str(source)
        build_command = "cargo build --release -p qsync-prototypes --bin m1-tcp"
    elif runner == "docker":
        if not has_docker:
            print("docker not found; use --runner cargo", file=sys.stderr)
            return 2
        inspect = run(["docker", "image", "inspect", docker_image])
        if inspect.returncode != 0:
            print(f"docker image not found: {docker_image}", file=sys.stderr)
            print(inspect.stderr, end="", file=sys.stderr)
            return 2
        docker = shutil.which("docker") or "docker"
        command_prefix = [
            docker,
            "run",
            "--rm",
            "-v",
            f"{source.parent}:/data:ro",
            docker_image,
        ]
        source_arg = f"/data/{source.name}"
        build_command = f"docker build --target m1-runtime -t {docker_image} ."
        binary = None
    else:
        print("no runner available: install cargo or docker", file=sys.stderr)
        return 2

    def tool_version(command: list[str]) -> str:
        if shutil.which(command[0]) is None:
            return ""
        try:
            return run(command).stdout.strip()
        except OSError:
            return ""

    experiment = config.get("experiment", "m1")
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_dir = ROOT / "experiments/results" / f"{experiment}-{stamp}"
    out_dir.mkdir(parents=True, exist_ok=False)

    git_commit = tool_version(["git", "rev-parse", "HEAD"])

    meta = {
        "experiment": experiment,
        "date_utc": datetime.now(timezone.utc).isoformat(),
        "config_path": str(config_path.relative_to(ROOT)),
        "config": config,
        "source": str(source),
        "source_arg": source_arg,
        "source_size": source.stat().st_size,
        "host": platform.node(),
        "platform": platform.platform(),
        "uname": " ".join(os.uname()),
        "cpu_count": os.cpu_count(),
        "python": sys.version,
        "runner": runner,
        "docker_image": docker_image if runner == "docker" else None,
        "docker_version": tool_version(["docker", "--version"]) if runner == "docker" else None,
        "rustc": tool_version(["rustc", "--version"]),
        "cargo": tool_version(["cargo", "--version"]),
        "git_commit": git_commit,
        "build_command": build_command,
        "binary": str(binary) if binary is not None else None,
    }
    (out_dir / "meta.json").write_text(json.dumps(meta, indent=2, ensure_ascii=False) + "\n")

    repeats = args.repeats or int(config.get("repeats", 3))
    buffer_sizes = config["buffer_sizes"]
    chunk_sizes = config["chunk_sizes"]
    connections = config["connections"]

    rows: list[dict[str, object]] = []
    raw_path = out_dir / "raw.jsonl"
    with raw_path.open("w", encoding="utf-8") as raw:
        for buffer_size in buffer_sizes:
            for chunk_size in chunk_sizes:
                for connection_count in connections:
                    for repeat in range(1, repeats + 1):
                        command = command_prefix + [
                            "local",
                            "--file",
                            source_arg,
                            "--connections",
                            str(connection_count),
                            "--buffer-size",
                            str(buffer_size),
                            "--chunk-size",
                            str(chunk_size),
                        ]
                        started = time.time()
                        proc = run(command)
                        wall = time.time() - started

                        record = {
                            "repeat": repeat,
                            "buffer_size": buffer_size,
                            "chunk_size": chunk_size,
                            "connections": connection_count,
                            "command": command,
                            "ok": proc.returncode == 0,
                            "process_wall_s": wall,
                            "stdout": proc.stdout,
                            "stderr": proc.stderr,
                        }

                        if proc.returncode != 0:
                            raw.write(json.dumps(record, ensure_ascii=False) + "\n")
                            raw.flush()
                            print(proc.stderr, end="", file=sys.stderr)
                            print(f"run failed: {' '.join(command)}", file=sys.stderr)
                            return proc.returncode

                        lines = [line for line in proc.stdout.splitlines() if line.strip()]
                        if not lines:
                            print("empty stdout from m1-tcp local", file=sys.stderr)
                            return 3
                        result = json.loads(lines[-1])
                        record["result"] = result
                        raw.write(json.dumps(record, ensure_ascii=False) + "\n")
                        raw.flush()

                        sender = result.get("sender") or {}
                        receiver = result.get("receiver") or {}
                        rows.append(
                            {
                                "repeat": repeat,
                                "buffer_size": buffer_size,
                                "chunk_size": chunk_size,
                                "connections": connection_count,
                                "wall_ms": result.get("wall_ms"),
                                "sender_throughput_mib_s": sender.get("throughput_mib_s"),
                                "receiver_throughput_mib_s": receiver.get("throughput_mib_s"),
                                "output_size_ok": result.get("output_size_ok"),
                            }
                        )
                        print(
                            f"conn={connection_count:>2} buffer={buffer_size:>6} "
                            f"chunk={chunk_size:>6} repeat={repeat}/{repeats} "
                            f"sender={sender.get('throughput_mib_s', 0):.1f} MiB/s "
                            f"receiver={receiver.get('throughput_mib_s', 0):.1f} MiB/s"
                        )

    csv_path = out_dir / "runs.csv"
    fields = [
        "repeat",
        "buffer_size",
        "chunk_size",
        "connections",
        "wall_ms",
        "sender_throughput_mib_s",
        "receiver_throughput_mib_s",
        "output_size_ok",
    ]
    with csv_path.open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        writer.writerows(rows)

    print("\nmedian sender throughput (MiB/s):")
    groups: dict[tuple[str, str, int], list[float]] = {}
    for row in rows:
        key = (str(row["buffer_size"]), str(row["chunk_size"]), int(row["connections"]))
        value = row["sender_throughput_mib_s"]
        if isinstance(value, (int, float)):
            groups.setdefault(key, []).append(float(value))
    for key in sorted(groups, key=lambda item: item[2]):
        values = groups[key]
        print(f"  conn={key[2]:>2} buffer={key[0]:>6} chunk={key[1]:>6} median={statistics.median(values):8.1f}")

    print(f"\nresults: {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
