#!/usr/bin/env python3
"""Run one real-SSH kill -9 / resume check in Docker.

The server container runs a real sshd and qsync server. The client container
starts qsync, waits until its progress reaches the configured percentage, then
SIGKILLs the remote qsync server. A second run must resume from the committed
bitmap and produce a destination with the same SHA-256 as the source.
"""

from __future__ import annotations

import argparse
import json
import queue
import re
import subprocess
import sys
import threading
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

SCRIPT_DIR = Path(__file__).resolve().parent
sys.path.insert(0, str(SCRIPT_DIR))
import run_m5_baseline as base  # noqa: E402

PROGRESS_RE = re.compile(r"qsync: sent ([\d.]+) MiB")
MIB = 1024 * 1024


def qsync_command(config: dict) -> list[str]:
    return [
        "qsync",
        "send",
        f"/data/{config['source_name']}",
        f"root@server:/data/{config['dest_name']}",
        "--parallel",
        str(config["parallel"]),
        "--chunk-size",
        config["chunk_size"],
        "--port-range",
        config["port_range"],
        "--remote-bin",
        "/usr/local/bin/qsync",
    ]


def crash_when_reached(
    client: str,
    server: str,
    command: list[str],
    target_mib: float,
    timeout: float,
) -> tuple[list[str], int, bool, bool]:
    process = subprocess.Popen(
        ["docker", "exec", client, *command],
        text=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
    )
    lines: queue.Queue[str | None] = queue.Queue()

    def read_stderr() -> None:
        assert process.stderr is not None
        for line in process.stderr:
            lines.put(line)
        lines.put(None)

    reader = threading.Thread(target=read_stderr, daemon=True)
    reader.start()

    output: list[str] = []
    killed = False
    timed_out = False
    deadline = time.monotonic() + timeout
    while True:
        if process.poll() is not None and lines.empty():
            break
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            timed_out = True
            process.kill()
            break
        try:
            line = lines.get(timeout=min(0.5, max(0.01, remaining)))
        except queue.Empty:
            continue
        if line is None:
            break
        output.append(line)
        match = PROGRESS_RE.search(line)
        if match and float(match.group(1)) >= target_mib and not killed:
            kill_result = base.docker_exec(
                server,
                ["pkill", "-9", "-f", "/usr/local/bin/qsync server"],
                timeout=10,
            )
            if kill_result.returncode != 0:
                process.kill()
                try:
                    process.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    pass
                raise RuntimeError(
                    f"pkill failed: {kill_result.stderr[-500:]}"
                )
            killed = True
    try:
        returncode = process.wait(timeout=30)
    except subprocess.TimeoutExpired:
        process.kill()
        returncode = process.wait(timeout=10)
    return output, returncode, killed, timed_out


def parse_meta(path: Path) -> dict:
    data = path.read_bytes()
    if data[:8] != b"QSYNMETA":
        raise RuntimeError("unexpected meta magic")
    version = int.from_bytes(data[8:12], "big")
    file_size = int.from_bytes(data[28:36], "big")
    chunk_size = int.from_bytes(data[36:40], "big")
    chunk_count = int.from_bytes(data[40:48], "big")
    bitmap_len = int.from_bytes(data[80:84], "big")
    bitmap = data[88 : 88 + bitmap_len]
    committed_chunks = sum(bin(byte).count("1") for byte in bitmap)
    committed_bytes = 0
    for chunk_id in range(chunk_count):
        if bitmap[chunk_id // 8] & (1 << (chunk_id % 8)):
            committed_bytes += min(chunk_size, file_size - chunk_id * chunk_size)
    return {
        "version": version,
        "file_size": file_size,
        "chunk_size": chunk_size,
        "chunk_count": chunk_count,
        "bitmap_len": bitmap_len,
        "committed_chunks": committed_chunks,
        "committed_bytes": committed_bytes,
    }


def parse_stats(stderr: str) -> dict | None:
    matches = base.QSYNC_STATS_RE.findall(stderr)
    if not matches:
        return None
    bytes_sent, elapsed, mib_s, chunks, resumed = matches[-1]
    return {
        "bytes_sent": int(bytes_sent),
        "elapsed_s": float(elapsed),
        "sender_mib_s": float(mib_s),
        "chunks": int(chunks),
        "resumed": int(resumed),
    }


def list_data(server: str) -> set[str]:
    result = base.docker_exec(server, ["ls", "-1", "/data"], timeout=30)
    return set(result.stdout.splitlines()) if result.returncode == 0 else set()


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--keep-volumes", action="store_true")
    parser.add_argument("--timeout", type=float)
    args = parser.parse_args()

    config_path = args.config
    if not config_path.is_absolute():
        config_path = base.ROOT / config_path
    config = json.loads(config_path.read_text(encoding="utf-8"))
    if args.timeout is not None:
        config["timeout"] = args.timeout
    config.setdefault("tmpfs_size_mb", 3072)
    if config["backing"] != "volume":
        raise SystemExit("m5-resume expects backing=volume")
    size = base.parse_size(config["size"])
    if size % MIB != 0:
        raise SystemExit("source size must be a multiple of 1 MiB")

    if not args.skip_build:
        base.build_image(config["image"], "m5-runtime")
    base.ensure_image(config["image"])

    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    suffix = uuid.uuid4().hex[:8]
    result_dir = base.ROOT / "experiments" / "results" / f"m5-resume-{timestamp}-{suffix}"
    result_dir.mkdir(parents=True, exist_ok=True)
    private_key, public_key = base.generate_key(result_dir)
    ssh_config = base.write_ssh_config(result_dir)

    network = f"qsync-m5-resume-net-{suffix}"
    base.run_command(["docker", "network", "create", network], 60, check=True)
    client = server = ""
    volumes: list[str] = []
    record: dict = {
        "date_utc": datetime.now(timezone.utc).isoformat(),
        "commit": base.git_commit(),
        "config": str(config_path.relative_to(base.ROOT)),
        "config_values": config,
        "image": config["image"],
        "image_id": base.image_id(config["image"]),
        "docker_version": base.docker_version(),
        "docker_info": base.docker_info(),
        "host": base.host_info(),
        "source_size": size,
        "crash_percent": config["crash_percent"],
    }
    success = False
    try:
        scenario = {
            "name": f"crash-{config['backing']}",
            "size": config["size"],
            "backing": config["backing"],
        }
        client, server, volumes = base.start_scenario(
            scenario,
            config,
            network,
            suffix,
            private_key,
            public_key,
            ssh_config,
        )
        base.generate_source(
            client,
            config["source_name"],
            size,
            timeout=max(900, size // (50 * MIB) + 120),
        )
        actual_size = base.file_size(client, f"/data/{config['source_name']}")
        if actual_size != size:
            raise RuntimeError(f"source size mismatch: {actual_size} != {size}")
        source_hash = base.file_sha256(
            client,
            f"/data/{config['source_name']}",
            timeout=max(600, size // (100 * MIB) + 120),
        )
        record["source_sha256"] = source_hash
        if not source_hash:
            raise RuntimeError("failed to hash source")

        command = qsync_command(config)
        target_mib = size * config["crash_percent"] / 100 / MIB
        print(
            f"crash run: target {config['crash_percent']}% ({target_mib:.1f} MiB)",
            flush=True,
        )
        lines, crash_rc, killed, timed_out = crash_when_reached(
            client,
            server,
            command,
            target_mib,
            config["timeout"],
        )
        record["crash"] = {
            "killed": killed,
            "timed_out": timed_out,
            "returncode": crash_rc,
            "stderr_tail": "".join(lines[-20:]),
        }
        if not killed:
            raise RuntimeError("server was not killed at the requested progress")
        time.sleep(0.5)

        meta_path = result_dir / "crash.meta"
        copy = base.run_command(
            [
                "docker",
                "cp",
                f"{server}:/data/{config['dest_name']}.qsync.meta",
                str(meta_path),
            ],
            30,
        )
        if copy.returncode != 0:
            raise RuntimeError(
                f"failed to copy crash meta: {copy.stderr[-500:]}"
            )
        meta = parse_meta(meta_path)
        record["crash"]["meta"] = meta
        entries = list_data(server)
        record["crash"]["part_exists"] = (
            f"{config['dest_name']}.qsync.part" in entries
        )
        record["crash"]["dest_exists"] = config["dest_name"] in entries
        if meta["committed_chunks"] == 0:
            raise RuntimeError("no committed chunks before the crash")
        if meta["file_size"] != size:
            raise RuntimeError("crash meta has the wrong file size")

        print(
            f"committed {meta['committed_chunks']}/{meta['chunk_count']} chunks "
            f"({meta['committed_bytes']} bytes); resuming",
            flush=True,
        )
        timeout = config.get("timeout", 900)
        result = base.run_command(["docker", "exec", client, *command], timeout=timeout)
        stats = parse_stats(result.stderr)
        dest_hash = base.file_sha256(
            server,
            f"/data/{config['dest_name']}",
            timeout=max(600, size // (100 * MIB) + 120),
        )
        entries = list_data(server)
        residual = [
            name
            for name in (
                f"{config['dest_name']}.qsync.part",
                f"{config['dest_name']}.qsync.meta",
                f"{config['dest_name']}.qsync.meta.tmp",
            )
            if name in entries
        ]
        record["resume"] = {
            "returncode": result.returncode,
            "stats": stats,
            "dest_sha256": dest_hash,
            "hash_match": bool(dest_hash and dest_hash == source_hash),
            "residual": residual,
            "stderr_tail": result.stderr[-2000:],
        }
        remaining_bytes = size - meta["committed_bytes"]
        success = (
            result.returncode == 0
            and stats is not None
            and stats["resumed"] > 0
            and stats["resumed"] == meta["committed_chunks"]
            and stats["bytes_sent"] == remaining_bytes
            and record["resume"]["hash_match"]
            and not residual
        )
        record["success"] = success
        record["remaining_bytes"] = remaining_bytes
        print(
            f"resume: rc={result.returncode} resumed={stats and stats['resumed']} "
            f"sent={stats and stats['bytes_sent']} hash_match="
            f"{record['resume']['hash_match']} residual={residual}",
            flush=True,
        )
    finally:
        if client or server:
            base.cleanup_containers(
                client,
                server,
                volumes,
                keep_volumes=args.keep_volumes,
            )
            if args.keep_volumes and volumes:
                print(f"kept volumes: {', '.join(volumes)}", flush=True)
        base.run_command(["docker", "network", "rm", network], 60)

    (result_dir / "meta.json").write_text(
        json.dumps(record, indent=2, sort_keys=True) + "\n", encoding="utf-8"
    )
    (result_dir / "raw.jsonl").write_text(
        json.dumps(record, sort_keys=True) + "\n", encoding="utf-8"
    )
    print(f"wrote {result_dir.relative_to(base.ROOT)}")
    print(f"success={success}")
    return 0 if success else 1


if __name__ == "__main__":
    raise SystemExit(main())
