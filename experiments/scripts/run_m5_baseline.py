#!/usr/bin/env python3
"""Run reproducible M5 real-SSH baselines in Docker.

The script starts one server container running a real OpenSSH daemon and one
client container running qsync. The two containers share a user-defined Docker
network, so the SSH control channel and the TCP data connections are real
process/network paths, not an in-process fake SSH. It is still a container
network, not a physical NIC; the report must say so.
"""

from __future__ import annotations

import argparse
import csv
import json
import os
import platform
import re
import shutil
import socket
import subprocess
import sys
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path
from statistics import median

ROOT = Path(__file__).resolve().parents[2]
MIB = 1024 * 1024
QSYNC_STATS_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)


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
    command: list[str], timeout: float, check: bool = False
) -> subprocess.CompletedProcess[str]:
    try:
        result = subprocess.run(
            command,
            cwd=ROOT,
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


def docker_exec(
    container: str, args: list[str], timeout: float = 60.0, check: bool = False
) -> subprocess.CompletedProcess[str]:
    return run_command(["docker", "exec", container, *args], timeout, check=check)


def docker_read(container: str, path: str, timeout: float = 30.0) -> str:
    result = docker_exec(container, ["cat", path], timeout=timeout)
    return result.stdout if result.returncode == 0 else ""


def docker_version() -> str:
    result = run_command(
        ["docker", "version", "--format", "{{.Server.Version}}"], timeout=15
    )
    return result.stdout.strip() or "unknown"


def docker_info() -> str:
    result = run_command(
        ["docker", "info", "--format", "CPUs={{.NCPU}} Mem={{.MemTotal}}"], timeout=15
    )
    return result.stdout.strip() or "unknown"


def proc_value(path: str, key: str) -> str:
    try:
        for line in Path(path).read_text(errors="replace").splitlines():
            if line.lower().startswith(key.lower()):
                return line.split(":", 1)[1].strip()
    except OSError:
        pass
    return ""


def host_info() -> dict:
    values: dict[str, str] = {}
    uname = run_command(["uname", "-a"], timeout=10)
    values["uname"] = uname.stdout.strip() if uname.returncode == 0 else "unknown"

    cpu = run_command(
        ["sysctl", "-n", "machdep.cpu.brand_string"], timeout=10
    )
    cpu_model = cpu.stdout.strip() if cpu.returncode == 0 else ""
    values["cpu_model"] = cpu_model or proc_value("/proc/cpuinfo", "model name") or "unknown"

    memory = run_command(["sysctl", "-n", "hw.memsize"], timeout=10)
    memory_bytes = memory.stdout.strip() if memory.returncode == 0 else ""
    if not memory_bytes:
        mem_total = proc_value("/proc/meminfo", "MemTotal:")
        if mem_total:
            fields = mem_total.split()
            if fields and fields[0].isdigit():
                memory_bytes = str(int(fields[0]) * 1024)
    values["memory_bytes"] = memory_bytes or "unknown"

    values["hostname"] = socket.gethostname()
    values["platform"] = platform.platform()
    values["cpu_count"] = str(os.cpu_count() or "unknown")
    return values


def git_commit() -> str:
    result = run_command(["git", "rev-parse", "HEAD"], timeout=10)
    return result.stdout.strip() if result.returncode == 0 else "unknown"


def build_image(image: str, target: str) -> None:
    command = ["docker", "build", "--target", target, "-t", image]
    for name in ("HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"):
        value = os.environ.get(name)
        if value:
            command.extend(["--build-arg", f"{name}={value}"])
    command.append(".")
    print("+", " ".join(command), flush=True)
    subprocess.run(command, cwd=ROOT, check=True)


def ensure_image(image: str) -> None:
    result = run_command(["docker", "image", "inspect", image], timeout=30)
    if result.returncode != 0:
        raise SystemExit(f"image not found: {image} (run without --skip-build)")


def image_id(image: str) -> str:
    result = run_command(
        ["docker", "image", "inspect", "--format", "{{.Id}}", image], timeout=30
    )
    return result.stdout.strip() if result.returncode == 0 else "unknown"


def generate_key(result_dir: Path) -> tuple[Path, Path]:
    private_key = result_dir / "id_ed25519"
    public_key = result_dir / "id_ed25519.pub"
    if not private_key.exists():
        run_command(
            [
                "ssh-keygen",
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-f",
                str(private_key),
            ],
            timeout=30,
            check=True,
        )
    if not public_key.exists():
        raise SystemExit(f"missing SSH public key: {public_key}")
    return private_key, public_key


def write_ssh_config(result_dir: Path) -> Path:
    config = result_dir / "ssh_config"
    config.write_text(
        "Host server\n"
        "    HostName server\n"
        "    User root\n"
        "    IdentityFile /root/.ssh/id_ed25519\n"
        "    IdentitiesOnly yes\n"
        "    StrictHostKeyChecking no\n"
        "    UserKnownHostsFile /dev/null\n"
        "    LogLevel ERROR\n",
        encoding="utf-8",
    )
    return config


def container_data_args(scenario: dict, volume: str | None, config: dict) -> list[str]:
    if scenario["backing"] == "tmpfs":
        return ["--tmpfs", f"/data:rw,size={config['tmpfs_size_mb']}m"]
    if volume is None:
        raise RuntimeError("volume-backed scenario has no volume")
    return ["-v", f"{volume}:/data"]


def start_scenario(
    scenario: dict,
    config: dict,
    network: str,
    suffix: str,
    private_key: Path,
    public_key: Path,
    ssh_config: Path,
) -> tuple[str, str, list[str]]:
    name = f"qsync-m5-{scenario['name']}-{suffix}"
    client = f"{name}-client"
    server = f"{name}-server"
    volumes: list[str] = []
    client_volume = None
    server_volume = None
    if scenario["backing"] == "volume":
        client_volume = f"{name}-client-data"
        server_volume = f"{name}-server-data"
        run_command(["docker", "volume", "create", client_volume], 30, check=True)
        run_command(["docker", "volume", "create", server_volume], 30, check=True)
        volumes = [client_volume, server_volume]

    image = config["image"]
    try:
        run_command(
            [
                "docker",
                "run",
                "-d",
                "--name",
                client,
                "--network",
                network,
                "--network-alias",
                "client",
                *container_data_args(scenario, client_volume, config),
                image,
                "sleep",
                "infinity",
            ],
            60,
            check=True,
        )
        run_command(
            [
                "docker",
                "run",
                "-d",
                "--name",
                server,
                "--network",
                network,
                "--network-alias",
                "server",
                *container_data_args(scenario, server_volume, config),
                image,
                "sleep",
                "infinity",
            ],
            60,
            check=True,
        )

        run_command(
            ["docker", "exec", server, "chmod", "700", "/root/.ssh"],
            30,
            check=True,
        )
        for source, target, mode in (
            (public_key, "/root/.ssh/authorized_keys", "600"),
            (private_key, "/root/.ssh/id_ed25519", "600"),
            (ssh_config, "/root/.ssh/config", "600"),
        ):
            container = server if "authorized_keys" in target else client
            run_command(
                ["docker", "cp", str(source), f"{container}:{target}"],
                30,
                check=True,
            )
            run_command(
                ["docker", "exec", container, "chown", "root:root", target],
                30,
                check=True,
            )
            run_command(
                ["docker", "exec", container, "chmod", mode, target],
                30,
                check=True,
            )
        run_command(
            ["docker", "exec", "-d", server, "/usr/sbin/sshd", "-D", "-e"],
            30,
            check=True,
        )
        wait_for_ssh(client)
    except Exception:
        cleanup_containers(client, server, volumes, keep_volumes=False)
        raise
    return client, server, volumes


def wait_for_ssh(client: str, timeout: float = 30.0) -> None:
    deadline = time.monotonic() + timeout
    last_error = ""
    while time.monotonic() < deadline:
        result = docker_exec(
            client,
            [
                "ssh",
                "-q",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=1",
                "server",
                "true",
            ],
            timeout=5,
        )
        if result.returncode == 0:
            return
        last_error = result.stderr.strip()
        time.sleep(0.2)
    raise RuntimeError(f"sshd did not become reachable: {last_error[-500:]}")


def cleanup_containers(
    client: str, server: str, volumes: list[str], keep_volumes: bool
) -> None:
    for container in (client, server):
        if container:
            run_command(["docker", "rm", "-f", container], 30)
    if not keep_volumes:
        for volume in volumes:
            run_command(["docker", "volume", "rm", volume], 30)


def generate_source(
    client: str, source_name: str, size: int, timeout: float
) -> None:
    if size % MIB != 0:
        raise SystemExit(f"source size must be a multiple of 1 MiB: {size}")
    command = [
        "dd",
        "if=/dev/urandom",
        f"of=/data/{source_name}",
        "bs=1M",
        f"count={size // MIB}",
        "conv=fsync",
        "status=none",
    ]
    result = docker_exec(client, command, timeout=timeout)
    if result.returncode != 0:
        raise RuntimeError(f"generate source failed: {result.stderr[-1000:]}")


def file_sha256(container: str, path: str, timeout: float) -> str:
    result = docker_exec(container, ["sha256sum", path], timeout=timeout)
    if result.returncode != 0:
        return ""
    fields = result.stdout.strip().split()
    return fields[0] if fields else ""


def file_size(container: str, path: str) -> int | None:
    result = docker_exec(container, ["stat", "-c", "%s", path], timeout=30)
    if result.returncode != 0:
        return None
    try:
        return int(result.stdout.strip())
    except ValueError:
        return None


def start_iperf_server(server: str) -> None:
    result = run_command(
        ["docker", "exec", "-d", server, "iperf3", "-s", "-p", "5201"],
        30,
    )
    if result.returncode != 0:
        raise RuntimeError(f"start iperf3 server: {result.stderr[-500:]}")
    time.sleep(0.5)
    check = docker_exec(server, ["pgrep", "-x", "iperf3"], timeout=10)
    if check.returncode != 0:
        raise RuntimeError("iperf3 server did not start")


def run_iperf(client: str, parallel: int, seconds: int = 5) -> dict:
    last_error = ""
    for _ in range(3):
        result = docker_exec(
            client,
            [
                "iperf3",
                "-c",
                "server",
                "-p",
                "5201",
                "-t",
                str(seconds),
                "-P",
                str(parallel),
                "-J",
            ],
            timeout=seconds + 30,
        )
        if result.returncode == 0:
            try:
                payload = json.loads(result.stdout)
                bits = payload["end"]["sum_received"]["bits_per_second"]
                return {
                    "parallel": parallel,
                    "seconds": seconds,
                    "mib_s": bits / 8 / MIB,
                }
            except (KeyError, TypeError, json.JSONDecodeError) as error:
                last_error = str(error)
        else:
            last_error = result.stderr.strip()[-500:]
        time.sleep(0.5)
    return {"parallel": parallel, "seconds": seconds, "error": last_error}


def disk_baselines(
    client: str,
    server: str,
    source_name: str,
    source_size: int,
    count_mib: int,
) -> dict:
    result: dict[str, object] = {}
    write_command = [
        "dd",
        "if=/dev/zero",
        "of=/data/disk-baseline.bin",
        "bs=1M",
        f"count={count_mib}",
        "conv=fdatasync",
        "status=none",
    ]
    started = time.monotonic()
    write = docker_exec(server, write_command, timeout=max(300, count_mib // 50 + 60))
    elapsed = time.monotonic() - started
    if write.returncode == 0 and elapsed > 0:
        result["server_write_mib_s"] = count_mib / elapsed
    else:
        result["server_write_error"] = write.stderr[-500:]
    docker_exec(server, ["rm", "-f", "/data/disk-baseline.bin"], timeout=30)

    read_mib = min(count_mib, source_size // MIB)
    read_command = [
        "dd",
        f"if=/data/{source_name}",
        "of=/dev/null",
        "bs=1M",
        f"count={read_mib}",
        "status=none",
    ]
    started = time.monotonic()
    read = docker_exec(client, read_command, timeout=max(300, read_mib // 50 + 60))
    elapsed = time.monotonic() - started
    if read.returncode == 0 and elapsed > 0:
        result["client_read_mib_s"] = read_mib / elapsed
    else:
        result["client_read_error"] = read.stderr[-500:]
    return result


def parse_elapsed(value: str) -> float | None:
    parts = value.strip().split(":")
    try:
        if len(parts) == 3:
            return int(parts[0]) * 3600 + int(parts[1]) * 60 + float(parts[2])
        if len(parts) == 2:
            return int(parts[0]) * 60 + float(parts[1])
        return float(parts[0])
    except ValueError:
        return None


def parse_time_v(text: str) -> dict:
    fields: dict[str, str] = {}
    for line in text.splitlines():
        if ": " not in line:
            continue
        key, value = line.split(": ", 1)
        fields[key.strip()] = value.strip()
    result: dict[str, object] = {}
    for key, target in (
        ("User time (seconds)", "user_s"),
        ("System time (seconds)", "system_s"),
        ("Maximum resident set size (kbytes)", "max_rss_kib"),
    ):
        value = fields.get(key)
        if value is None:
            continue
        try:
            result[target] = float(value)
        except ValueError:
            pass
    percent = fields.get("Percent of CPU this job got")
    if percent:
        try:
            result["cpu_percent"] = float(percent.rstrip("%"))
        except ValueError:
            pass
    elapsed = fields.get("Elapsed (wall clock) time (h:mm:ss or m:ss)")
    if elapsed:
        parsed = parse_elapsed(elapsed)
        if parsed is not None:
            result["elapsed_s"] = parsed
    status = fields.get("Exit status")
    if status:
        try:
            result["exit_status"] = int(status)
        except ValueError:
            pass
    return result


def clean_destination(server: str, dest_name: str) -> None:
    docker_exec(
        server,
        [
            "rm",
            "-f",
            f"/data/{dest_name}",
            f"/data/{dest_name}.qsync.part",
            f"/data/{dest_name}.qsync.meta",
            f"/data/{dest_name}.qsync.meta.tmp",
            "/data/qsync-server-time.log",
        ],
        timeout=30,
        check=True,
    )


def data_entries(server: str) -> set[str]:
    result = docker_exec(server, ["ls", "-1", "/data"], timeout=30)
    if result.returncode != 0:
        return set()
    return set(result.stdout.splitlines())


def run_one(
    config: dict,
    scenario: dict,
    client: str,
    server: str,
    parallel: int,
    repeat: int,
    source_name: str,
    dest_name: str,
    source_size: int,
    source_hash: str,
    timeout: float,
) -> dict:
    clean_destination(server, dest_name)
    command = [
        "/usr/bin/time",
        "-v",
        "-o",
        "/data/qsync-client-time.log",
        "qsync",
        "send",
        f"/data/{source_name}",
        f"root@server:/data/{dest_name}",
        "--parallel",
        str(parallel),
        "--chunk-size",
        config["chunk_size"],
        "--port-range",
        config["port_range"],
        "--remote-bin",
        "/usr/local/bin/qsync-server-timed",
    ]
    started = time.monotonic()
    result = docker_exec(client, command, timeout=timeout)
    exec_wall_s = time.monotonic() - started
    client_time = parse_time_v(docker_read(client, "/data/qsync-client-time.log"))
    server_time = parse_time_v(docker_read(server, "/data/qsync-server-time.log"))

    stats = None
    matches = QSYNC_STATS_RE.findall(result.stderr)
    if matches:
        bytes_sent, elapsed, mib_s, chunks, resumed = matches[-1]
        stats = {
            "bytes_sent": int(bytes_sent),
            "elapsed_s": float(elapsed),
            "sender_mib_s": float(mib_s),
            "chunks": int(chunks),
            "resumed": int(resumed),
        }

    dest_size = file_size(server, f"/data/{dest_name}")
    dest_hash = file_sha256(
        server,
        f"/data/{dest_name}",
        timeout=max(300, source_size // (100 * MIB) + 60),
    )
    entries = data_entries(server)
    residual = [
        name
        for name in (
            f"{dest_name}.qsync.part",
            f"{dest_name}.qsync.meta",
            f"{dest_name}.qsync.meta.tmp",
        )
        if name in entries
    ]
    hash_match = bool(source_hash and dest_hash == source_hash)
    dest_size_ok = dest_size == source_size
    success = (
        result.returncode == 0
        and hash_match
        and dest_size_ok
        and not residual
    )
    client_rss = client_time.get("max_rss_kib")
    server_rss = server_time.get("max_rss_kib")
    return {
        "scenario": scenario["name"],
        "backing": scenario["backing"],
        "size": source_size,
        "parallel": parallel,
        "repeat": repeat,
        "warmup": repeat < 0,
        "command": command,
        "returncode": result.returncode,
        "timed_out": result.returncode == 124,
        "exec_wall_s": exec_wall_s,
        "success": success,
        "source_sha256": source_hash,
        "dest_sha256": dest_hash,
        "hash_match": hash_match,
        "dest_size": dest_size,
        "dest_size_ok": dest_size_ok,
        "residual": residual,
        "stats": stats,
        "client_time": client_time,
        "server_time": server_time,
        "client_rss_mib": (client_rss / 1024) if client_rss is not None else None,
        "server_rss_mib": (server_rss / 1024) if server_rss is not None else None,
        "stderr_tail": result.stderr[-2000:],
    }


def flatten_row(entry: dict) -> dict:
    stats = entry.get("stats") or {}
    client_time = entry.get("client_time") or {}
    server_time = entry.get("server_time") or {}
    wall_s = client_time.get("elapsed_s", entry.get("exec_wall_s"))
    return {
        "label": (
            f"{entry['scenario']}-p{entry['parallel']}-"
            f"{'warmup' if entry['warmup'] else 'r' + str(entry['repeat'])}"
        ),
        "scenario": entry["scenario"],
        "backing": entry["backing"],
        "size": entry["size"],
        "parallel": entry["parallel"],
        "repeat": entry["repeat"],
        "success": entry["success"],
        "returncode": entry["returncode"],
        "wall_s": wall_s,
        "exec_wall_s": entry["exec_wall_s"],
        "sender_mib_s": stats.get("sender_mib_s"),
        "bytes_sent": stats.get("bytes_sent"),
        "chunks": stats.get("chunks"),
        "resumed": stats.get("resumed"),
        "client_cpu_percent": client_time.get("cpu_percent"),
        "server_cpu_percent": server_time.get("cpu_percent"),
        "client_rss_mib": entry["client_rss_mib"],
        "server_rss_mib": entry["server_rss_mib"],
        "hash_match": entry["hash_match"],
        "dest_size_ok": entry["dest_size_ok"],
        "residual": ",".join(entry["residual"]),
    }


def summarize(rows: list[dict]) -> dict:
    groups: dict[tuple[str, int], list[dict]] = {}
    for row in rows:
        groups.setdefault((row["scenario"], row["parallel"]), []).append(row)
    summary: dict[str, dict] = {}
    for (scenario, parallel), group in sorted(groups.items()):
        entry: dict[str, object] = {
            "scenario": scenario,
            "parallel": parallel,
            "attempts": len(group),
            "successes": sum(1 for row in group if row["success"]),
        }
        for field in (
            "sender_mib_s",
            "wall_s",
            "client_cpu_percent",
            "server_cpu_percent",
            "client_rss_mib",
            "server_rss_mib",
        ):
            values = [row[field] for row in group if row[field] is not None]
            if values:
                entry[field] = {
                    "median": median(values),
                    "min": min(values),
                    "max": max(values),
                }
        summary[f"{scenario}/p{parallel}"] = entry
    return summary


def write_outputs(
    result_dir: Path,
    config_path: Path,
    config: dict,
    meta: dict,
    raw: list[dict],
    rows: list[dict],
    summary: dict,
) -> None:
    result_dir.mkdir(parents=True, exist_ok=True)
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
        "scenario",
        "backing",
        "size",
        "parallel",
        "repeat",
        "success",
        "returncode",
        "wall_s",
        "exec_wall_s",
        "sender_mib_s",
        "bytes_sent",
        "chunks",
        "resumed",
        "client_cpu_percent",
        "server_cpu_percent",
        "client_rss_mib",
        "server_rss_mib",
        "hash_match",
        "dest_size_ok",
        "residual",
    ]
    with (result_dir / "runs.csv").open("w", newline="", encoding="utf-8") as handle:
        writer = csv.DictWriter(handle, fieldnames=fields)
        writer.writeheader()
        for row in rows:
            writer.writerow({field: row.get(field) for field in fields})


def print_summary(summary: dict) -> None:
    print()
    print(
        "scenario/parallel  success  sender_MiB/s (median)  "
        "wall_s (median)  client_rss_MiB  server_rss_MiB"
    )
    for key, entry in summary.items():
        sender = entry.get("sender_mib_s", {}).get("median")
        wall = entry.get("wall_s", {}).get("median")
        client_rss = entry.get("client_rss_mib", {}).get("median")
        server_rss = entry.get("server_rss_mib", {}).get("median")
        print(
            f"{key:18s}  {entry['successes']}/{entry['attempts']}      "
            f"{(f'{sender:.1f}' if sender is not None else '-'):>10s}          "
            f"{(f'{wall:.2f}' if wall is not None else '-'):>8s}      "
            f"{(f'{client_rss:.1f}' if client_rss is not None else '-'):>10s}      "
            f"{(f'{server_rss:.1f}' if server_rss is not None else '-'):>10s}"
        )


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("config", type=Path)
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--only", action="append", default=[])
    parser.add_argument("--repeats", type=int)
    parser.add_argument("--keep-volumes", action="store_true")
    parser.add_argument("--timeout", type=float, default=1800.0)
    args = parser.parse_args()

    if not shutil.which("docker"):
        raise SystemExit("docker is required")
    if not shutil.which("ssh-keygen"):
        raise SystemExit("ssh-keygen is required on the host")

    config_path = args.config
    if not config_path.is_absolute():
        config_path = ROOT / config_path
    config = json.loads(config_path.read_text(encoding="utf-8"))
    if args.repeats is not None:
        config["repeats"] = args.repeats
    selected = set(args.only)
    scenarios = [
        scenario
        for scenario in config["scenarios"]
        if not selected or scenario["name"] in selected
    ]
    if not scenarios:
        raise SystemExit(f"no scenario matched: {sorted(selected)}")
    if args.only:
        missing = selected - {scenario["name"] for scenario in scenarios}
        if missing:
            raise SystemExit(f"unknown scenario: {sorted(missing)}")

    if not args.skip_build:
        build_image(config["image"], "m5-runtime")
    ensure_image(config["image"])

    timestamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    suffix = uuid.uuid4().hex[:8]
    result_dir = ROOT / "experiments" / "results" / f"m5-baseline-{timestamp}-{suffix}"
    result_dir.mkdir(parents=True, exist_ok=True)
    private_key, public_key = generate_key(result_dir)
    ssh_config = write_ssh_config(result_dir)

    network = f"qsync-m5-net-{timestamp}-{suffix}"
    run_command(["docker", "network", "create", network], 60, check=True)

    raw: list[dict] = []
    rows: list[dict] = []
    scenario_meta: dict[str, dict] = {}
    all_success = True
    try:
        for scenario in scenarios:
            print(f"\n=== scenario {scenario['name']} ({scenario['size']}, "
                  f"{scenario['backing']}) ===", flush=True)
            volumes: list[str] = []
            client = server = ""
            started = datetime.now(timezone.utc)
            try:
                client, server, volumes = start_scenario(
                    scenario,
                    config,
                    network,
                    suffix,
                    private_key,
                    public_key,
                    ssh_config,
                )
                start_iperf_server(server)
                iperf = run_iperf(client, 1)
                iperf_parallel = run_iperf(client, 8)
                disk = {}
                size = parse_size(scenario["size"])
                generate_source(
                    client,
                    config["source_name"],
                    size,
                    timeout=max(900, size // (50 * MIB) + 120),
                )
                actual_size = file_size(client, f"/data/{config['source_name']}")
                if actual_size != size:
                    raise RuntimeError(
                        f"source size mismatch: {actual_size} != {size}"
                    )
                if scenario["backing"] == "volume":
                    disk = disk_baselines(
                        client,
                        server,
                        config["source_name"],
                        size,
                        min(config["disk_baseline_mib"], size // MIB),
                    )
                source_hash = file_sha256(
                    client,
                    f"/data/{config['source_name']}",
                    timeout=max(600, size // (100 * MIB) + 120),
                )
                if not source_hash:
                    raise RuntimeError("failed to hash source")
                scenario_meta[scenario["name"]] = {
                    "started": started.isoformat(),
                    "size": size,
                    "source_sha256": source_hash,
                    "iperf_p1": iperf,
                    "iperf_p8": iperf_parallel,
                    "disk": disk,
                }

                for parallel in scenario["parallels"]:
                    for warmup_index in range(config.get("warmup", 0)):
                        print(
                            f"warmup {scenario['name']} p{parallel} "
                            f"{warmup_index + 1}",
                            flush=True,
                        )
                        entry = run_one(
                            config,
                            scenario,
                            client,
                            server,
                            parallel,
                            -1 - warmup_index,
                            config["source_name"],
                            config["dest_name"],
                            size,
                            source_hash,
                            args.timeout,
                        )
                        if not entry["success"]:
                            raise RuntimeError(
                                f"warmup failed: {entry['stderr_tail'][-1000:]}"
                            )
                    for repeat in range(config["repeats"]):
                        print(
                            f"run {scenario['name']} p{parallel} repeat {repeat}",
                            flush=True,
                        )
                        entry = run_one(
                            config,
                            scenario,
                            client,
                            server,
                            parallel,
                            repeat,
                            config["source_name"],
                            config["dest_name"],
                            size,
                            source_hash,
                            args.timeout,
                        )
                        raw.append(entry)
                        row = flatten_row(entry)
                        rows.append(row)
                        if not row["success"]:
                            all_success = False
                            print(
                                f"  failed: rc={entry['returncode']} "
                                f"hash_match={entry['hash_match']} "
                                f"residual={entry['residual']}",
                                file=sys.stderr,
                            )
            finally:
                if client or server:
                    cleanup_containers(
                        client,
                        server,
                        volumes,
                        keep_volumes=args.keep_volumes,
                    )
                    if args.keep_volumes and volumes:
                        print(f"kept volumes: {', '.join(volumes)}", flush=True)
    finally:
        run_command(["docker", "network", "rm", network], 60)

    meta = {
        "date_utc": datetime.now(timezone.utc).isoformat(),
        "commit": git_commit(),
        "config": str(config_path.relative_to(ROOT)),
        "config_values": config,
        "image": config["image"],
        "image_id": image_id(config["image"]),
        "docker_version": docker_version(),
        "docker_info": docker_info(),
        "host": host_info(),
        "scenarios": scenario_meta,
        "notes": [
            "Containers share a user-defined Docker bridge network; this is "
            "real sshd and TCP, not a physical NIC.",
            "Root key-only SSH is enabled only inside the isolated test "
            "containers.",
        ],
    }
    summary = summarize(rows)
    write_outputs(result_dir, config_path, config, meta, raw, rows, summary)
    print_summary(summary)
    print(f"\nwrote {result_dir.relative_to(ROOT)}")
    return 0 if all_success and rows else 1


if __name__ == "__main__":
    raise SystemExit(main())
