#!/usr/bin/env python3
"""Compare M1 raw TCP against M2 framing/checksum throughput."""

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


def tool_version(command: list[str]) -> str:
    if shutil.which(command[0]) is None:
        return ""
    try:
        return run(command).stdout.strip()
    except OSError:
        return ""


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "config",
        nargs="?",
        default=str(ROOT / "experiments/configs/m2-compare.json"),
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
    docker_image = args.docker_image or config.get("docker_image", "qsync-proto:dev")
    has_cargo = shutil.which("cargo") is not None
    has_docker = shutil.which("docker") is not None

    if runner == "auto":
        runner = "cargo" if has_cargo else "docker" if has_docker else ""

    implementations = config.get("implementations", ["m1-tcp", "m2-chunk"])
    build_command = ""

    if runner == "cargo":
        if not has_cargo:
            print("cargo not found; use --runner docker", file=sys.stderr)
            return 2
        build_command = (
            "cargo build --release -p qsync-prototypes --bin m1-tcp --bin m2-chunk"
        )
        if not args.skip_build:
            build = run(
                [
                    "cargo",
                    "build",
                    "--release",
                    "-p",
                    "qsync-prototypes",
                    "--bin",
                    "m1-tcp",
                    "--bin",
                    "m2-chunk",
                ]
            )
            if build.returncode != 0:
                print(build.stdout, end="", file=sys.stderr)
                print(build.stderr, end="", file=sys.stderr)
                return build.returncode
        for implementation in implementations:
            binary = ROOT / "target/release" / implementation
            if not binary.exists():
                print(f"binary missing: {binary}", file=sys.stderr)
                return 2
        command_prefix = None
    elif runner == "docker":
        if not has_docker:
            print("docker not found; use --runner cargo", file=sys.stderr)
            return 2
        build_parts = [
            "docker",
            "build",
            "--target",
            "proto-runtime",
            "-t",
            docker_image,
        ]
        for name in ("HTTP_PROXY", "HTTPS_PROXY"):
            value = os.environ.get(name) or os.environ.get(name.lower())
            if value:
                build_parts.extend(["--build-arg", f"{name}={value}"])
        build_command = " ".join(build_parts)
        if not args.skip_build:
            build = run(build_parts)
            if build.returncode != 0:
                print(build.stdout, end="", file=sys.stderr)
                print(build.stderr, end="", file=sys.stderr)
                return build.returncode
        inspect = run(["docker", "image", "inspect", docker_image])
        if inspect.returncode != 0:
            print(f"docker image not found: {docker_image}", file=sys.stderr)
            print(inspect.stderr, end="", file=sys.stderr)
            return 2
        command_prefix = None
    else:
        print("no runner available: install cargo or docker", file=sys.stderr)
        return 2

    tmpfs = bool(config.get("tmpfs", False))
    if tmpfs and runner != "docker":
        print("tmpfs mode requires the docker runner", file=sys.stderr)
        return 2

    experiment = config.get("experiment", "m2-compare")
    try:
        config_label = str(config_path.relative_to(ROOT))
    except ValueError:
        config_label = str(config_path)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_dir = ROOT / "experiments/results" / f"{experiment}-{stamp}"
    out_dir.mkdir(parents=True, exist_ok=False)

    meta = {
        "experiment": experiment,
        "date_utc": datetime.now(timezone.utc).isoformat(),
        "config_path": config_label,
        "config": config,
        "source": str(source),
        "source_arg": (
            "/work/src.bin"
            if tmpfs
            else "/data/" + source.name
            if runner == "docker"
            else str(source)
        ),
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
        "git_commit": tool_version(["git", "rev-parse", "HEAD"]),
        "build_command": build_command,
    }
    (out_dir / "meta.json").write_text(
        json.dumps(meta, indent=2, ensure_ascii=False) + "\n"
    )

    repeats = args.repeats or int(config.get("repeats", 3))
    chunk_sizes = config["chunk_sizes"]
    connections = config["connections"]
    source_arg = meta["source_arg"]
    m1_buffer_size = config.get("m1_buffer_size", "1MiB")
    warmup = int(config.get("warmup", 1))

    def local_command(
        implementation: str, chunk_size: str, connection_count: int
    ) -> list[str]:
        if runner == "docker" and tmpfs:
            inner = (
                f"cp /data/{source.name} /work/src.bin && "
                f"/usr/local/bin/{implementation} local --file /work/src.bin "
                f"--out /out/out.bin --connections {connection_count} "
                f"--chunk-size {chunk_size}"
            )
            if implementation == "m1-tcp":
                inner += f" --buffer-size {m1_buffer_size}"
            command = [
                "docker",
                "run",
                "--rm",
                "--tmpfs",
                "/work:rw,size=2g",
                "--tmpfs",
                "/out:rw,size=3g",
                "-v",
                f"{source.parent}:/data:ro",
                "--entrypoint",
                "bash",
                docker_image,
                "-c",
                inner,
            ]
        elif runner == "docker":
            command = [
                "docker",
                "run",
                "--rm",
                "-v",
                f"{source.parent}:/data:ro",
                "--entrypoint",
                f"/usr/local/bin/{implementation}",
                docker_image,
                "local",
                "--file",
                source_arg,
                "--connections",
                str(connection_count),
                "--chunk-size",
                str(chunk_size),
            ]
        else:
            command = [
                str(ROOT / "target/release" / implementation),
                "local",
                "--file",
                source_arg,
                "--connections",
                str(connection_count),
                "--chunk-size",
                str(chunk_size),
            ]
        if implementation == "m1-tcp":
            command.extend(["--buffer-size", m1_buffer_size])
        return command

    for warmup_index in range(warmup):
        for chunk_size in chunk_sizes:
            for connection_count in connections:
                for implementation in implementations:
                    command = local_command(implementation, chunk_size, connection_count)
                    proc = run(command)
                    if proc.returncode != 0:
                        print(proc.stderr, end="", file=sys.stderr)
                        print(
                            f"warmup {warmup_index + 1} failed: {' '.join(command)}",
                            file=sys.stderr,
                        )
                        return proc.returncode
        print(f"warmup {warmup_index + 1}/{warmup} complete")

    rows: list[dict[str, object]] = []
    raw_path = out_dir / "raw.jsonl"
    with raw_path.open("w", encoding="utf-8") as raw:
        schedule = [
            (implementation, chunk_size, connection_count, repeat)
            for chunk_size in chunk_sizes
            for connection_count in connections
            for repeat in range(1, repeats + 1)
            for implementation in implementations
        ]
        for implementation, chunk_size, connection_count, repeat in schedule:
            command = local_command(implementation, chunk_size, connection_count)

            started = time.time()
            proc = run(command)
            wall = time.time() - started

            record = {
                "implementation": implementation,
                "repeat": repeat,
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

            lines = [
                line for line in proc.stdout.splitlines() if line.strip()
            ]
            if not lines:
                print(f"empty stdout from {implementation}", file=sys.stderr)
                return 3
            result = json.loads(lines[-1])
            record["result"] = result
            raw.write(json.dumps(record, ensure_ascii=False) + "\n")
            raw.flush()

            sender = result.get("sender") or {}
            receiver = result.get("receiver") or {}
            row = {
                "implementation": implementation,
                "repeat": repeat,
                "chunk_size": chunk_size,
                "connections": connection_count,
                "wall_ms": result.get("wall_ms"),
                "sender_throughput_mib_s": sender.get("throughput_mib_s"),
                "receiver_throughput_mib_s": receiver.get("throughput_mib_s"),
                "output_size_ok": result.get("output_size_ok"),
                "file_hash_ok": result.get("file_hash_ok"),
                "chunk_hashes_ok": result.get("chunk_hashes_ok"),
            }
            rows.append(row)
            print(
                f"{implementation:>8} conn={connection_count:>2} "
                f"chunk={chunk_size:>6} repeat={repeat}/{repeats} "
                f"sender={sender.get('throughput_mib_s', 0):.1f} MiB/s "
                f"receiver={receiver.get('throughput_mib_s', 0):.1f} MiB/s "
                f"hash_ok={row['file_hash_ok']} chunks_ok={row['chunk_hashes_ok']}"
            )

    csv_path = out_dir / "runs.csv"
    fields = [
        "implementation",
        "repeat",
        "chunk_size",
        "connections",
        "wall_ms",
        "sender_throughput_mib_s",
        "receiver_throughput_mib_s",
        "output_size_ok",
        "file_hash_ok",
        "chunk_hashes_ok",
    ]
    with csv_path.open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        writer.writerows(rows)

    print("\nmedian sender throughput (MiB/s):")
    groups: dict[tuple[str, str, int], list[float]] = {}
    for row in rows:
        value = row["sender_throughput_mib_s"]
        if not isinstance(value, (int, float)):
            continue
        key = (str(row["implementation"]), str(row["chunk_size"]), int(row["connections"]))
        groups.setdefault(key, []).append(float(value))

    for key in sorted(groups, key=lambda item: (item[2], item[0])):
        values = groups[key]
        print(
            f"  {key[0]:>8} conn={key[2]:>2} chunk={key[1]:>6} "
            f"median={statistics.median(values):8.1f} "
            f"min={min(values):8.1f} max={max(values):8.1f}"
        )

    if "m1-tcp" in implementations and "m2-chunk" in implementations:
        print("\nM2 / M1 sender throughput:")
        for chunk_size in chunk_sizes:
            for connection_count in connections:
                m1 = groups.get(("m1-tcp", str(chunk_size), int(connection_count)))
                m2 = groups.get(("m2-chunk", str(chunk_size), int(connection_count)))
                if not m1 or not m2:
                    continue
                m1_median = statistics.median(m1)
                m2_median = statistics.median(m2)
                ratio = m2_median / m1_median if m1_median else 0.0
                print(
                    f"  conn={connection_count:>2} chunk={chunk_size:>6} "
                    f"m1={m1_median:8.1f} m2={m2_median:8.1f} ratio={ratio:5.2f}"
                )

    print(f"\nresults: {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
