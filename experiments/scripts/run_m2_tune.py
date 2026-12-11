#!/usr/bin/env python3
"""Tune the M2 in-flight chunk window and post-transfer verification cost."""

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
        default=str(ROOT / "experiments/configs/m2-tune.json"),
        help="JSON config path",
    )
    parser.add_argument("--repeats", type=int, default=None)
    parser.add_argument("--skip-build", action="store_true")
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

    if shutil.which("docker") is None:
        print("docker not found; this tuning runner is Docker-only", file=sys.stderr)
        return 2

    docker_image = args.docker_image or config.get("docker_image", "qsync-proto:dev")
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

    experiment = config.get("experiment", "m2-tune")
    try:
        config_label = str(config_path.relative_to(ROOT))
    except ValueError:
        config_label = str(config_path)
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    out_dir = ROOT / "experiments/results" / f"{experiment}-{stamp}"
    out_dir.mkdir(parents=True, exist_ok=False)

    repeats = args.repeats or int(config.get("repeats", 3))
    connections = config["connections"]
    chunk_size = config["chunk_size"]
    inflights = config["inflight"]
    verifies = config["verify"]
    warmup = int(config.get("warmup", 1))
    tmpfs = bool(config.get("tmpfs", False))
    source_arg = "/work/src.bin" if tmpfs else f"/data/{source.name}"

    def m2_command(connection_count: int, inflight: int, verify: bool) -> list[str]:
        if tmpfs:
            inner = (
                f"cp /data/{source.name} /work/src.bin && "
                f"/usr/local/bin/m2-chunk local --file /work/src.bin "
                f"--out /out/out.bin --connections {connection_count} "
                f"--chunk-size {chunk_size} --inflight {inflight}"
            )
            if not verify:
                inner += " --no-verify"
            return [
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

        command = [
            "docker",
            "run",
            "--rm",
            "-v",
            f"{source.parent}:/data:ro",
            "--entrypoint",
            "/usr/local/bin/m2-chunk",
            docker_image,
            "local",
            "--file",
            source_arg,
            "--connections",
            str(connection_count),
            "--chunk-size",
            str(chunk_size),
            "--inflight",
            str(inflight),
        ]
        if not verify:
            command.append("--no-verify")
        return command

    meta = {
        "experiment": experiment,
        "date_utc": datetime.now(timezone.utc).isoformat(),
        "config_path": config_label,
        "config": config,
        "source": str(source),
        "source_arg": source_arg,
        "source_size": source.stat().st_size,
        "host": platform.node(),
        "platform": platform.platform(),
        "uname": " ".join(os.uname()),
        "cpu_count": os.cpu_count(),
        "python": sys.version,
        "runner": "docker",
        "docker_image": docker_image,
        "docker_version": tool_version(["docker", "--version"]),
        "git_commit": tool_version(["git", "rev-parse", "HEAD"]),
        "build_command": build_command,
    }
    (out_dir / "meta.json").write_text(
        json.dumps(meta, indent=2, ensure_ascii=False) + "\n"
    )

    for warmup_index in range(warmup):
        for connection_count in connections:
            for inflight in inflights:
                for verify in verifies:
                    command = m2_command(connection_count, inflight, verify)
                    proc = run(command)
                    if proc.returncode != 0:
                        print(proc.stderr, end="", file=sys.stderr)
                        print(f"warmup {warmup_index + 1} failed: {' '.join(command)}", file=sys.stderr)
                        return proc.returncode
        print(f"warmup {warmup_index + 1}/{warmup} complete")

    rows: list[dict[str, object]] = []
    raw_path = out_dir / "raw.jsonl"
    with raw_path.open("w", encoding="utf-8") as raw:
        for connection_count in connections:
            for repeat in range(1, repeats + 1):
                for inflight in inflights:
                    for verify in verifies:
                        command = m2_command(connection_count, inflight, verify)

                        started = time.time()
                        proc = run(command)
                        wall = time.time() - started

                        record = {
                            "connections": connection_count,
                            "repeat": repeat,
                            "inflight": inflight,
                            "verify": verify,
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
                            print("empty stdout from m2-chunk", file=sys.stderr)
                            return 3
                        result = json.loads(lines[-1])
                        record["result"] = result
                        raw.write(json.dumps(record, ensure_ascii=False) + "\n")
                        raw.flush()

                        sender = result.get("sender") or {}
                        receiver = result.get("receiver") or {}
                        row = {
                            "connections": connection_count,
                            "repeat": repeat,
                            "inflight": inflight,
                            "verify": verify,
                            "process_wall_s": wall,
                            "sender_wall_ms": result.get("wall_ms"),
                            "sender_throughput_mib_s": sender.get("throughput_mib_s"),
                            "receiver_throughput_mib_s": receiver.get("throughput_mib_s"),
                            "output_size_ok": result.get("output_size_ok"),
                            "file_hash_ok": result.get("file_hash_ok"),
                            "chunk_hashes_ok": result.get("chunk_hashes_ok"),
                        }
                        rows.append(row)
                        print(
                            f"conn={connection_count:>2} repeat={repeat}/{repeats} "
                            f"inflight={inflight:>2} verify={str(verify):>5} "
                            f"sender={sender.get('throughput_mib_s', 0):7.1f} MiB/s "
                            f"wall={wall:6.2f}s "
                            f"hash_ok={row['file_hash_ok']} chunks_ok={row['chunk_hashes_ok']}"
                        )

    csv_path = out_dir / "runs.csv"
    fields = [
        "connections",
        "repeat",
        "inflight",
        "verify",
        "process_wall_s",
        "sender_wall_ms",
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

    print("\nmedians by connection / inflight / verify:")
    groups: dict[tuple[int, int, bool], list[dict[str, object]]] = {}
    for row in rows:
        key = (
            int(row["connections"]),
            int(row["inflight"]),
            bool(row["verify"]),
        )
        groups.setdefault(key, []).append(row)

    for key in sorted(groups):
        group = groups[key]
        senders = [
            float(row["sender_throughput_mib_s"])
            for row in group
            if isinstance(row["sender_throughput_mib_s"], (int, float))
        ]
        walls = [
            float(row["process_wall_s"])
            for row in group
            if isinstance(row["process_wall_s"], (int, float))
        ]
        print(
            f"  conn={key[0]:>2} inflight={key[1]:>2} verify={str(key[2]):>5} "
            f"sender={statistics.median(senders):7.1f} MiB/s "
            f"wall={statistics.median(walls):6.2f}s"
        )

    bad_output = [row for row in rows if row["output_size_ok"] is not True]
    bad_verify = [
        row
        for row in rows
        if row["verify"] and (row["file_hash_ok"] is not True or row["chunk_hashes_ok"] is not True)
    ]
    if bad_output or bad_verify:
        print(
            f"\nintegrity failures: output={len(bad_output)} verify={len(bad_verify)}",
            file=sys.stderr,
        )
        return 4

    print(f"\nresults: {out_dir}")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
