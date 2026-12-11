#!/usr/bin/env python3
"""Validate qsync through a NAT/firewall router in Docker.

Topology:

    client 172.30.0.2 -- client-net -- router 172.30.0.254
    router 172.31.0.254 -- server-net -- server 172.31.0.2

The router DNATs SSH and the qsync data port range to the server, masquerades
client traffic, and only forwards the explicitly allowed ports. The positive
run must complete with a matching SHA-256. The negative run asks qsync to use
a port range that is DNATed but not allowed by the firewall; the client must
fail to connect. This is a Linux container NAT, not a hardware firewall.
"""

from __future__ import annotations

import argparse
import csv
import ipaddress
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

ROOT = Path(__file__).resolve().parents[2]
MIB = 1024 * 1024
QSYNC_STATS_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
READY_PORT_RE = re.compile(r"sent ready port=(\d+)")
ANSI_RE = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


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


def docker_shell(
    container: str, script: str, timeout: float = 60.0, check: bool = False
) -> subprocess.CompletedProcess[str]:
    return docker_exec(container, ["sh", "-c", script], timeout, check=check)


def strip_ansi(text: str) -> str:
    return ANSI_RE.sub("", text)


def git_commit() -> str:
    result = run_command(["git", "rev-parse", "HEAD"], timeout=10)
    return result.stdout.strip() if result.returncode == 0 else "unknown"


def image_id(image: str) -> str:
    result = run_command(
        ["docker", "image", "inspect", "--format", "{{.Id}}", image], timeout=30
    )
    return result.stdout.strip() if result.returncode == 0 else "unknown"


def docker_version() -> str:
    result = run_command(
        ["docker", "version", "--format", "{{.Server.Version}}"], timeout=15
    )
    return result.stdout.strip() or "unknown"


def host_info() -> dict[str, str]:
    return {
        "hostname": socket.gethostname(),
        "platform": platform.platform(),
        "cpu_count": str(os.cpu_count() or "unknown"),
    }


def build_image(image: str) -> None:
    command = ["docker", "build", "--target", "m5-runtime", "-t", image]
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


def write_ssh_config(result_dir: Path, host: str, port: int) -> Path:
    config = result_dir / "ssh_config"
    config.write_text(
        f"Host {host}\n"
        f"    HostName {host}\n"
        f"    Port {port}\n"
        "    User root\n"
        "    IdentityFile /root/.ssh/id_ed25519\n"
        "    IdentitiesOnly yes\n"
        "    StrictHostKeyChecking no\n"
        "    UserKnownHostsFile /dev/null\n"
        "    LogLevel ERROR\n",
        encoding="utf-8",
    )
    return config


def iptables(router: str, *args: str, timeout: float = 30.0) -> None:
    docker_exec(router, ["iptables", "-w", "5", *args], timeout, check=True)


def configure_router(
    router: str,
    client_subnet: str,
    server_subnet: str,
    router_ip: str,
    server_ip: str,
    ssh_port: int,
    data_start: int,
    data_end: int,
    dnat_end: int,
) -> None:
    docker_exec(router, ["sysctl", "-w", "net.ipv4.ip_forward=1"], 30, check=True)
    iptables(router, "-t", "nat", "-F")
    iptables(router, "-F", "FORWARD")
    iptables(router, "-P", "FORWARD", "DROP")

    iptables(
        router,
        "-A",
        "FORWARD",
        "-m",
        "conntrack",
        "--ctstate",
        "ESTABLISHED,RELATED",
        "-j",
        "ACCEPT",
    )
    iptables(
        router,
        "-A",
        "FORWARD",
        "-s",
        client_subnet,
        "-d",
        server_ip,
        "-p",
        "tcp",
        "--dport",
        "22",
        "-j",
        "ACCEPT",
    )
    iptables(
        router,
        "-A",
        "FORWARD",
        "-s",
        client_subnet,
        "-d",
        server_ip,
        "-p",
        "tcp",
        "--dport",
        f"{data_start}:{data_end}",
        "-j",
        "ACCEPT",
    )

    iptables(
        router,
        "-t",
        "nat",
        "-A",
        "PREROUTING",
        "-d",
        router_ip,
        "-p",
        "tcp",
        "--dport",
        str(ssh_port),
        "-j",
        "DNAT",
        "--to-destination",
        f"{server_ip}:22",
    )
    iptables(
        router,
        "-t",
        "nat",
        "-A",
        "PREROUTING",
        "-d",
        router_ip,
        "-p",
        "tcp",
        "--dport",
        f"{data_start}:{dnat_end}",
        "-j",
        "DNAT",
        "--to-destination",
        server_ip,
    )
    iptables(
        router,
        "-t",
        "nat",
        "-A",
        "POSTROUTING",
        "-s",
        client_subnet,
        "-d",
        server_subnet,
        "-j",
        "MASQUERADE",
    )


def copy_ssh_material(
    client: str,
    server: str,
    private_key: Path,
    public_key: Path,
    ssh_config: Path,
) -> None:
    docker_exec(server, ["chmod", "700", "/root/.ssh"], 30, check=True)
    docker_exec(client, ["chmod", "700", "/root/.ssh"], 30, check=True)
    run_command(
        ["docker", "cp", str(public_key), f"{server}:/root/.ssh/authorized_keys"],
        30,
        check=True,
    )
    run_command(
        ["docker", "cp", str(private_key), f"{client}:/root/.ssh/id_ed25519"],
        30,
        check=True,
    )
    run_command(
        ["docker", "cp", str(ssh_config), f"{client}:/root/.ssh/config"],
        30,
        check=True,
    )
    docker_exec(
        server,
        ["chown", "root:root", "/root/.ssh/authorized_keys"],
        30,
        check=True,
    )
    docker_exec(
        client,
        ["chown", "root:root", "/root/.ssh/id_ed25519", "/root/.ssh/config"],
        30,
        check=True,
    )
    docker_exec(
        server, ["chmod", "600", "/root/.ssh/authorized_keys"], 30, check=True
    )
    docker_exec(
        client,
        ["chmod", "600", "/root/.ssh/id_ed25519", "/root/.ssh/config"],
        30,
        check=True,
    )


def start_sshd(server: str) -> None:
    run_command(
        ["docker", "exec", "-d", server, "/usr/sbin/sshd", "-D", "-e"],
        15,
        check=True,
    )
    deadline = time.monotonic() + 15
    while time.monotonic() < deadline:
        result = docker_exec(server, ["pgrep", "-x", "sshd"], 10)
        if result.returncode == 0:
            return
        time.sleep(0.2)
    raise RuntimeError("sshd did not start on the server container")


def wait_for_ssh(client: str, host: str) -> None:
    deadline = time.monotonic() + 20
    last = None
    while time.monotonic() < deadline:
        result = docker_exec(
            client,
            [
                "ssh",
                "-F",
                "/root/.ssh/config",
                "-o",
                "BatchMode=yes",
                "-o",
                "ConnectTimeout=5",
                f"root@{host}",
                "true",
            ],
            timeout=15,
        )
        if result.returncode == 0:
            return
        last = result
        time.sleep(0.5)
    stderr = strip_ansi(last.stderr) if last else ""
    raise RuntimeError(f"SSH through the NAT router failed: {stderr[-2000:]}")


def sha256(container: str, path: str) -> str:
    result = docker_exec(container, ["sha256sum", path], 60, check=True)
    return result.stdout.split()[0]


def qsync_send(
    client: str,
    source: str,
    destination: str,
    parallel: int,
    chunk_size: str,
    port_range: str,
    timeout: float,
) -> subprocess.CompletedProcess[str]:
    return docker_exec(
        client,
        [
            "qsync",
            "send",
            source,
            destination,
            "--remote-bin",
            "/usr/local/bin/qsync",
            "--parallel",
            str(parallel),
            "--chunk-size",
            chunk_size,
            "--port-range",
            port_range,
            "--verbose",
        ],
        timeout=timeout,
    )


def run_once(
    client: str,
    server: str,
    host: str,
    dest: str,
    source: str,
    size: int,
    parallel: int,
    chunk_size: str,
    port_range: str,
    timeout: float,
) -> dict:
    started = time.monotonic()
    result = qsync_send(
        client,
        source,
        f"root@{host}:{dest}",
        parallel,
        chunk_size,
        port_range,
        timeout,
    )
    elapsed = time.monotonic() - started
    stderr = strip_ansi(result.stderr)
    stdout = strip_ansi(result.stdout)
    stats = QSYNC_STATS_RE.search(stderr)
    ready = READY_PORT_RE.search(stderr)
    if result.returncode != 0:
        raise RuntimeError(
            f"qsync failed ({result.returncode}) in {elapsed:.2f}s\n"
            f"stdout={stdout[-2000:]}\nstderr={stderr[-4000:]}"
        )
    if not stats:
        raise RuntimeError(f"no qsync stats line in stderr: {stderr[-4000:]}")
    sha_source = sha256(client, source)
    sha_dest = sha256(server, dest)
    if sha_source != sha_dest:
        raise RuntimeError(f"SHA-256 mismatch: source={sha_source} dest={sha_dest}")
    listing = docker_shell(server, "ls -la /data", 30, check=True).stdout
    for suffix in (".qsync.part", ".qsync.meta"):
        if f"{dest}{suffix}" in listing:
            raise RuntimeError(f"residual {dest}{suffix} remains:\n{listing}")
    sent, seconds, mib_s, chunks, resumed = stats.groups()
    return {
        "status": "ok",
        "elapsed_s": round(elapsed, 3),
        "bytes_sent": int(sent),
        "send_seconds": float(seconds),
        "mib_s": float(mib_s),
        "chunks": int(chunks),
        "resumed_chunks": int(resumed),
        "ready_port": int(ready.group(1)) if ready else None,
        "sha256": sha_source,
        "size": size,
        "parallel": parallel,
        "chunk_size": chunk_size,
        "port_range": port_range,
        "stdout": stdout,
        "stderr_tail": stderr[-4000:],
    }


def cleanup(containers: list[str], networks: list[str]) -> None:
    for name in containers:
        run_command(["docker", "rm", "-f", name], 30)
    for name in networks:
        run_command(["docker", "network", "rm", name], 30)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument(
        "config",
        type=Path,
        nargs="?",
        default=ROOT / "experiments/configs/m5-nat.json",
    )
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()

    config = json.loads(args.config.read_text(encoding="utf-8"))
    size = parse_size(config["size"])
    if size % MIB != 0:
        raise SystemExit("size must be a whole number of MiB")
    chunk_size = config["chunk_size"]
    if not chunk_size.upper().endswith("MIB"):
        raise SystemExit("chunk_size must use MiB in this harness")

    run_id = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    result_dir = ROOT / "experiments/results" / f"m5-nat-{run_id}"
    result_dir.mkdir(parents=True, exist_ok=False)
    print("result directory:", result_dir, flush=True)

    if not shutil.which("ssh-keygen"):
        raise SystemExit("ssh-keygen is required on the host")
    private_key, public_key = generate_key(result_dir)

    if not args.skip_build:
        build_image(config["image"])
    ensure_image(config["image"])

    client_subnet = ipaddress.ip_network(config["client_subnet"], strict=False)
    server_subnet = ipaddress.ip_network(config["server_subnet"], strict=False)
    if client_subnet.prefixlen != 24 or server_subnet.prefixlen != 24:
        raise SystemExit("this harness expects /24 client and server networks")
    client_ip = str(client_subnet.network_address + 2)
    server_ip = str(server_subnet.network_address + 2)
    router_client_ip = str(client_subnet.network_address + 254)
    router_server_ip = str(server_subnet.network_address + 254)

    ssh_port = int(config["ssh_port"])
    port_start = int(config["port_base"])
    port_count = int(config["port_count"])
    port_end = port_start + port_count - 1
    negative_start = int(config["negative_port_base"])
    negative_count = int(config["negative_port_count"])
    negative_end = negative_start + negative_count - 1
    dnat_end = max(port_end, negative_end)

    suffix = uuid.uuid4().hex[:6]
    prefix = f"qsync-m5nat-{suffix}"
    client = f"{prefix}-client"
    server = f"{prefix}-server"
    router = f"{prefix}-router"
    client_net = f"{prefix}-client-net"
    server_net = f"{prefix}-server-net"
    containers = [client, server, router]
    networks = [client_net, server_net]

    ssh_config = write_ssh_config(result_dir, router_client_ip, ssh_port)
    docker_exec_result = run_command(["docker", "--version"], 15)
    docker_version_text = docker_exec_result.stdout.strip()

    raw: dict[str, object] = {
        "experiment": "m5-nat",
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "git_commit": git_commit(),
        "docker": docker_version_text,
        "docker_server": docker_version(),
        "image": config["image"],
        "image_id": image_id(config["image"]),
        "host": host_info(),
        "topology": {
            "client": f"{client_ip}/24",
            "server": f"{server_ip}/24",
            "router_client": f"{router_client_ip}/24",
            "router_server": f"{router_server_ip}/24",
            "ssh_port": ssh_port,
            "data_ports": f"{port_start}-{port_end}",
            "negative_ports": f"{negative_start}-{negative_end}",
            "firewall": "DNAT + MASQUERADE; FORWARD allowlist",
        },
        "config": config,
    }

    started = time.monotonic()
    try:
        for network, subnet in (
            (client_net, client_subnet),
            (server_net, server_subnet),
        ):
            run_command(
                [
                    "docker",
                    "network",
                    "create",
                    "--driver",
                    "bridge",
                    "--subnet",
                    str(subnet),
                    network,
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
                router,
                "--privileged",
                "--sysctl",
                "net.ipv4.ip_forward=1",
                "--network",
                client_net,
                "--ip",
                router_client_ip,
                "--tmpfs",
                "/run:rw,size=64m",
                config["image"],
                "sleep",
                "infinity",
            ],
            60,
            check=True,
        )
        run_command(
            [
                "docker",
                "network",
                "connect",
                "--ip",
                router_server_ip,
                server_net,
                router,
            ],
            60,
            check=True,
        )
        for name, network, ip in (
            (client, client_net, client_ip),
            (server, server_net, server_ip),
        ):
            run_command(
                [
                    "docker",
                    "run",
                    "-d",
                    "--name",
                    name,
                    "--network",
                    network,
                    "--ip",
                    ip,
                    "--tmpfs",
                    f"/data:rw,size={config['tmpfs_size_mb']}m",
                    config["image"],
                    "sleep",
                    "infinity",
                ],
                60,
                check=True,
            )

        copy_ssh_material(client, server, private_key, public_key, ssh_config)
        start_sshd(server)
        configure_router(
            router,
            str(client_subnet),
            str(server_subnet),
            router_client_ip,
            server_ip,
            ssh_port,
            port_start,
            port_end,
            dnat_end,
        )
        wait_for_ssh(client, router_client_ip)

        iptables_dump = docker_shell(
            router, "iptables -S; echo; iptables -t nat -S", 30, check=True
        ).stdout
        (result_dir / "iptables.txt").write_text(iptables_dump, encoding="utf-8")
        raw["iptables"] = iptables_dump

        source = "/data/source.bin"
        dest = "/data/dest.bin"
        source_started = time.monotonic()
        docker_shell(
            client,
            f"dd if=/dev/urandom of={source} bs=1M count={size // MIB} "
            "conv=fsync status=none",
            timeout=max(120.0, size / MIB / 10.0),
            check=True,
        )
        raw["source_generation_s"] = round(time.monotonic() - source_started, 3)

        print("positive run: qsync through DNAT/MASQUERADE", flush=True)
        positive = run_once(
            client,
            server,
            router_client_ip,
            dest,
            source,
            size,
            int(config["parallel"]),
            chunk_size,
            f"{port_start}-{port_end}",
            float(config["timeout_seconds"]),
        )
        if positive["ready_port"] is not None and not (
            port_start <= positive["ready_port"] <= port_end
        ):
            raise RuntimeError(
                f"server bound port {positive['ready_port']} outside "
                f"{port_start}-{port_end}"
            )
        raw["positive"] = positive
        (result_dir / "positive.log").write_text(
            positive["stdout"] + "\n--- stderr ---\n" + positive["stderr_tail"],
            encoding="utf-8",
        )

        print("negative run: DNATed but firewall-blocked port range", flush=True)
        negative_started = time.monotonic()
        negative = qsync_send(
            client,
            source,
            f"root@{router_client_ip}:/data/negative.bin",
            1,
            chunk_size,
            f"{negative_start}-{negative_end}",
            float(config["timeout_seconds"]),
        )
        negative_elapsed = time.monotonic() - negative_started
        negative_stderr = strip_ansi(negative.stderr)
        raw["negative"] = {
            "returncode": negative.returncode,
            "elapsed_s": round(negative_elapsed, 3),
            "port_range": f"{negative_start}-{negative_end}",
            "stderr_tail": negative_stderr[-4000:],
            "blocked": negative.returncode != 0,
        }
        (result_dir / "negative.log").write_text(
            strip_ansi(negative.stdout)
            + "\n--- stderr ---\n"
            + negative_stderr,
            encoding="utf-8",
        )
        if negative.returncode != 4:
            raise RuntimeError(
                "negative run expected data-connection exit 4, got "
                f"{negative.returncode}"
            )
        deadline = time.monotonic() + 10
        while time.monotonic() < deadline:
            running = docker_exec(server, ["pgrep", "-f", "qsync server"], 10)
            if running.returncode != 0:
                break
            time.sleep(0.2)
        docker_shell(
            server,
            "rm -f /data/negative.bin /data/negative.bin.qsync.part "
            "/data/negative.bin.qsync.meta",
            30,
        )

        raw["status"] = "ok"
        raw["wall_s"] = round(time.monotonic() - started, 3)
        (result_dir / "meta.json").write_text(
            json.dumps(raw, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        with (result_dir / "raw.jsonl").open("w", encoding="utf-8") as handle:
            handle.write(json.dumps(raw["positive"], sort_keys=True) + "\n")
        with (result_dir / "runs.csv").open(
            "w", encoding="utf-8", newline=""
        ) as handle:
            writer = csv.DictWriter(
                handle,
                fieldnames=[
                    "status",
                    "size",
                    "parallel",
                    "chunk_size",
                    "port_range",
                    "ready_port",
                    "bytes_sent",
                    "elapsed_s",
                    "send_seconds",
                    "mib_s",
                    "chunks",
                    "resumed_chunks",
                    "sha256",
                ],
            )
            writer.writeheader()
            writer.writerow(
                {
                    key: raw["positive"][key]
                    for key in writer.fieldnames
                }
            )
        (result_dir / "summary.json").write_text(
            json.dumps(
                {
                    "status": "ok",
                    "positive": {
                        key: raw["positive"][key]
                        for key in (
                            "size",
                            "parallel",
                            "chunk_size",
                            "port_range",
                            "ready_port",
                            "mib_s",
                            "sha256",
                        )
                    },
                    "negative_blocked": raw["negative"]["blocked"],
                },
                indent=2,
                sort_keys=True,
            )
            + "\n",
            encoding="utf-8",
        )
        print(
            f"PASS: {positive['mib_s']} MiB/s, ready port "
            f"{positive['ready_port']}, negative exit {negative.returncode}",
            flush=True,
        )
        return 0
    except Exception as error:
        raw["status"] = "error"
        raw["error"] = str(error)
        (result_dir / "meta.json").write_text(
            json.dumps(raw, indent=2, sort_keys=True) + "\n", encoding="utf-8"
        )
        raise
    finally:
        if args.keep:
            print("kept containers:", ", ".join(containers), flush=True)
            print("kept networks:", ", ".join(networks), flush=True)
        else:
            cleanup(containers, networks)


if __name__ == "__main__":
    sys.exit(main())
