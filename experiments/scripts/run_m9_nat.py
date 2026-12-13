#!/usr/bin/env python3
"""M9 Q4: QUIC/TCP through a container NAT with UDP firewall rules.

Topology is the M5 NAT harness:

    client 172.32.0.2 -- client-net -- router 172.32.0.254
    router 172.33.0.254 -- server-net -- server 172.33.0.2

The router DNATs SSH, the qsync TCP data ports and the qsync UDP data ports,
masquerades client traffic, and only forwards the allowed ports.

Scenarios:
  1. explicit QUIC with UDP allowed: must complete and match SHA-256.
  2. auto with UDP allowed: the QUIC probe succeeds, but the low-RTT LAN
     selects TCP; the transfer must complete.
  3. auto with UDP blocked: the probe must time out and fall back to TCP.
  4. explicit QUIC with UDP blocked: must fail with exit code 4, no fallback.

Typical use:
  python3 -I experiments/scripts/run_m9_nat.py --skip-build
"""

from __future__ import annotations

import argparse
import ipaddress
import json
import re
import subprocess
import sys
import time
import uuid
from datetime import datetime, timezone
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "experiments" / "scripts"))

import run_m5_nat as m5  # noqa: E402

SUMMARY_RE = re.compile(
    r"qsync: sent (\d+) bytes in ([\d.]+)s \(([\d.]+) MiB/s\), "
    r"(\d+) chunks, (\d+) resumed"
)
SELECTED_RE = re.compile(
    r"data transport selected.*?protocol=(\w+).*?server_transport=(\w+)"
    r".*?auto_bbr=(true|false).*?transport=(\w+)"
)
AUTO_RE = re.compile(
    r"auto selected data transport.*?rtt_ms=([\d.]+)"
    r".*?handshake_lost_packets=(\d+).*?transport=(\w+)"
)


def configure_router_udp(
    router: str,
    client_subnet: str,
    server_subnet: str,
    router_ip: str,
    server_ip: str,
    ssh_port: int,
    data_start: int,
    data_end: int,
) -> None:
    m5.docker_exec(router, ["sysctl", "-w", "net.ipv4.ip_forward=1"], 30, check=True)
    m5.iptables(router, "-t", "nat", "-F")
    m5.iptables(router, "-F", "FORWARD")
    m5.iptables(router, "-P", "FORWARD", "DROP")
    m5.iptables(
        router,
        "-A", "FORWARD", "-m", "conntrack", "--ctstate",
        "ESTABLISHED,RELATED", "-j", "ACCEPT",
    )
    m5.iptables(
        router,
        "-A", "FORWARD", "-s", client_subnet, "-d", server_ip,
        "-p", "tcp", "--dport", "22", "-j", "ACCEPT",
    )
    m5.iptables(
        router,
        "-A", "FORWARD", "-s", client_subnet, "-d", server_ip,
        "-p", "tcp", "--dport", f"{data_start}:{data_end}", "-j", "ACCEPT",
    )
    m5.iptables(
        router,
        "-A", "FORWARD", "-s", client_subnet, "-d", server_ip,
        "-p", "udp", "--dport", f"{data_start}:{data_end}", "-j", "ACCEPT",
    )
    m5.iptables(
        router,
        "-t", "nat", "-A", "PREROUTING", "-d", router_ip,
        "-p", "tcp", "--dport", str(ssh_port), "-j", "DNAT",
        "--to-destination", f"{server_ip}:22",
    )
    m5.iptables(
        router,
        "-t", "nat", "-A", "PREROUTING", "-d", router_ip,
        "-p", "tcp", "--dport", f"{data_start}:{data_end}", "-j", "DNAT",
        "--to-destination", server_ip,
    )
    m5.iptables(
        router,
        "-t", "nat", "-A", "PREROUTING", "-d", router_ip,
        "-p", "udp", "--dport", f"{data_start}:{data_end}", "-j", "DNAT",
        "--to-destination", server_ip,
    )
    m5.iptables(
        router,
        "-t", "nat", "-A", "POSTROUTING", "-s", client_subnet,
        "-d", server_subnet, "-j", "MASQUERADE",
    )


def block_udp(router: str, start: int, end: int) -> None:
    m5.iptables(
        router,
        "-I", "FORWARD", "1", "-p", "udp", "--dport", f"{start}:{end}",
        "-j", "DROP",
    )


def send(
    client: str,
    router_ip: str,
    dest: str,
    protocol: str,
    config: dict,
    timeout: float,
) -> subprocess.CompletedProcess[str]:
    return m5.docker_exec(
        client,
        [
            "qsync",
            "send",
            "/data/source.bin",
            f"root@{router_ip}:{dest}",
            "--remote-bin",
            "/usr/local/bin/qsync",
            "--parallel",
            str(config["parallel"]),
            "--chunk-size",
            config["chunk_size"],
            "--port-range",
            f"{config['port_base']}-{config['port_base'] + config['port_count'] - 1}",
            "--protocol",
            protocol,
            "--overwrite",
        ],
        timeout=timeout,
    )


def parse(protocol: str, result: subprocess.CompletedProcess[str]) -> dict:
    stderr = m5.strip_ansi(result.stderr)
    stdout = m5.strip_ansi(result.stdout)
    text = stdout + "\n" + stderr
    row = {
        "protocol": protocol,
        "returncode": result.returncode,
        "selected": "",
        "server_transport": "",
        "auto_bbr": "",
        "rtt_ms": "",
        "handshake_lost_packets": "",
        "mib_s": "",
        "fallback": "QUIC probe failed; falling back to TCP" in text,
        "stderr_tail": stderr[-4000:],
        "stdout_tail": stdout[-1000:],
    }
    summary = SUMMARY_RE.search(stderr)
    if summary:
        row["mib_s"] = float(summary.group(3))
        row["elapsed_s"] = float(summary.group(2))
    selected = SELECTED_RE.search(text)
    if selected:
        row["selected"] = selected.group(4)
        row["server_transport"] = selected.group(2)
        row["auto_bbr"] = selected.group(3) == "true"
    auto = AUTO_RE.search(text)
    if auto:
        row["selected"] = auto.group(3)
        row["rtt_ms"] = float(auto.group(1))
        row["handshake_lost_packets"] = int(auto.group(2))
    return row


def run_scenario(
    client: str,
    server: str,
    router_ip: str,
    name: str,
    protocol: str,
    config: dict,
    result_dir: Path,
    timeout: float,
) -> dict:
    dest = f"/data/{name}.bin"
    m5.docker_shell(
        server,
        f"rm -f {dest} {dest}.qsync.part {dest}.qsync.meta",
        30,
        check=True,
    )
    started = time.monotonic()
    result = send(client, router_ip, dest, protocol, config, timeout)
    wall = time.monotonic() - started
    row = parse(protocol, result)
    row["scenario"] = name
    row["wall_s"] = round(wall, 3)
    (result_dir / f"{name}.log").write_text(
        m5.strip_ansi(result.stdout)
        + "\n--- stderr ---\n"
        + m5.strip_ansi(result.stderr),
        encoding="utf-8",
    )
    if result.returncode == 0:
        row["sha_ok"] = m5.sha256(client, "/data/source.bin") == m5.sha256(server, dest)
        listing = m5.docker_shell(server, "ls -la /data", 30, check=True).stdout
        row["no_sidecars"] = all(
            suffix not in listing for suffix in (".qsync.part", ".qsync.meta")
        )
    else:
        row["sha_ok"] = False
        row["no_sidecars"] = True
    m5.docker_shell(
        server,
        f"rm -f {dest} {dest}.qsync.part {dest}.qsync.meta",
        30,
    )
    return row


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "config",
        type=Path,
        nargs="?",
        default=ROOT / "experiments" / "configs" / "m9-nat.json",
    )
    parser.add_argument("--skip-build", action="store_true")
    parser.add_argument("--keep", action="store_true")
    args = parser.parse_args()

    config = json.loads(args.config.read_text(encoding="utf-8"))
    size = m5.parse_size(config["size"])
    run_id = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    result_dir = ROOT / "experiments" / "results" / f"m9-nat-{run_id}"
    result_dir.mkdir(parents=True, exist_ok=False)
    print("result directory:", result_dir, flush=True)

    if not args.skip_build:
        m5.build_image(config["image"])
    m5.ensure_image(config["image"])

    private_key, public_key = m5.generate_key(result_dir)
    client_subnet = ipaddress.ip_network(config["client_subnet"], strict=False)
    server_subnet = ipaddress.ip_network(config["server_subnet"], strict=False)
    client_ip = str(client_subnet.network_address + 2)
    server_ip = str(server_subnet.network_address + 2)
    router_client_ip = str(client_subnet.network_address + 254)
    router_server_ip = str(server_subnet.network_address + 254)
    ssh_port = int(config["ssh_port"])
    port_start = int(config["port_base"])
    port_end = port_start + int(config["port_count"]) - 1

    suffix = uuid.uuid4().hex[:6]
    prefix = f"qsync-m9nat-{suffix}"
    client = f"{prefix}-client"
    server = f"{prefix}-server"
    router = f"{prefix}-router"
    client_net = f"{prefix}-client-net"
    server_net = f"{prefix}-server-net"
    containers = [client, server, router]
    networks = [client_net, server_net]
    ssh_config = m5.write_ssh_config(result_dir, router_client_ip, ssh_port)

    raw: dict[str, object] = {
        "experiment": "m9-nat",
        "timestamp_utc": datetime.now(timezone.utc).isoformat(),
        "git_commit": m5.git_commit(),
        "docker": m5.docker_version(),
        "image": config["image"],
        "image_id": m5.image_id(config["image"]),
        "host": m5.host_info(),
        "topology": {
            "client": f"{client_ip}/24",
            "server": f"{server_ip}/24",
            "router_client": f"{router_client_ip}/24",
            "router_server": f"{router_server_ip}/24",
            "ssh_port": ssh_port,
            "data_ports": f"{port_start}-{port_end}",
            "firewall": "DNAT + MASQUERADE; TCP/UDP allowlist",
        },
        "config": config,
    }

    try:
        for network, subnet in ((client_net, client_subnet), (server_net, server_subnet)):
            m5.run_command(
                [
                    "docker", "network", "create", "--driver", "bridge",
                    "--subnet", str(subnet), network,
                ],
                60,
                check=True,
            )
        m5.run_command(
            [
                "docker", "run", "-d", "--name", router, "--privileged",
                "--sysctl", "net.ipv4.ip_forward=1",
                "--network", client_net, "--ip", router_client_ip,
                "--tmpfs", "/run:rw,size=64m", config["image"], "sleep", "infinity",
            ],
            60,
            check=True,
        )
        m5.run_command(
            ["docker", "network", "connect", "--ip", router_server_ip, server_net, router],
            60,
            check=True,
        )
        for name, network, ip in (
            (client, client_net, client_ip),
            (server, server_net, server_ip),
        ):
            m5.run_command(
                [
                    "docker", "run", "-d", "--name", name, "--network", network,
                    "--ip", ip, "--tmpfs",
                    f"/data:rw,size={config['tmpfs_size_mb']}m",
                    config["image"], "sleep", "infinity",
                ],
                60,
                check=True,
            )
        m5.copy_ssh_material(client, server, private_key, public_key, ssh_config)
        m5.start_sshd(server)
        configure_router_udp(
            router,
            str(client_subnet),
            str(server_subnet),
            router_client_ip,
            server_ip,
            ssh_port,
            port_start,
            port_end,
        )
        m5.wait_for_ssh(client, router_client_ip)
        raw["iptables"] = m5.docker_shell(
            router, "iptables -S; echo; iptables -t nat -S", 30, check=True
        ).stdout
        (result_dir / "iptables.txt").write_text(raw["iptables"], encoding="utf-8")

        m5.docker_shell(
            client,
            f"dd if=/dev/urandom of=/data/source.bin bs=1M count={size // m5.MIB} "
            "conv=fsync status=none",
            timeout=120,
            check=True,
        )

        scenarios = {}
        print("scenario 1: explicit QUIC, UDP allowed", flush=True)
        scenarios["quic_allowed"] = run_scenario(
            client, server, router_client_ip, "quic-allowed", "quic",
            config, result_dir, float(config["timeout_seconds"]),
        )
        print("scenario 2: auto, UDP allowed", flush=True)
        scenarios["auto_allowed"] = run_scenario(
            client, server, router_client_ip, "auto-allowed", "auto",
            config, result_dir, float(config["timeout_seconds"]),
        )
        print("scenario 3: auto, UDP blocked", flush=True)
        block_udp(router, port_start, port_end)
        scenarios["auto_udp_blocked"] = run_scenario(
            client, server, router_client_ip, "auto-udp-blocked", "auto",
            config, result_dir, float(config["timeout_seconds"]),
        )
        print("scenario 4: explicit QUIC, UDP blocked", flush=True)
        scenarios["quic_udp_blocked"] = run_scenario(
            client, server, router_client_ip, "quic-udp-blocked", "quic",
            config, result_dir, float(config["timeout_seconds"]),
        )
        raw["scenarios"] = scenarios
        (result_dir / "result.json").write_text(
            json.dumps(raw, indent=2, ensure_ascii=False), encoding="utf-8"
        )

        checks = {
            "quic_allowed_ok": scenarios["quic_allowed"]["returncode"] == 0
            and scenarios["quic_allowed"]["sha_ok"]
            and scenarios["quic_allowed"]["selected"] == "Quic",
            "auto_allowed_ok": scenarios["auto_allowed"]["returncode"] == 0
            and scenarios["auto_allowed"]["sha_ok"],
            "auto_blocked_fallback": scenarios["auto_udp_blocked"]["returncode"] == 0
            and scenarios["auto_udp_blocked"]["fallback"]
            and scenarios["auto_udp_blocked"]["selected"] == "Tcp",
            "quic_blocked_fails": scenarios["quic_udp_blocked"]["returncode"] == 4
            and not scenarios["quic_udp_blocked"]["fallback"],
        }
        raw["checks"] = checks
        (result_dir / "result.json").write_text(
            json.dumps(raw, indent=2, ensure_ascii=False), encoding="utf-8"
        )
        print(json.dumps(checks, indent=2), flush=True)
        return 0 if all(checks.values()) else 1
    finally:
        if not args.keep:
            m5.cleanup(containers, networks)


if __name__ == "__main__":
    sys.exit(main())
