"""Isolated Linux VM weak-network matrix, throughput, 4096-overload and disconnect-recovery runner.

Run inside an isolated network/PID namespace:
    sudo unshare -nmpf --mount-proc --kill-child python3 scripts/vpn/wan_matrix.py /path/to/bifrost
"""

import argparse
import json
import os
import resource
import subprocess as sp
import sys
import tempfile
import time
from pathlib import Path

import load

# Six-tier weak-network matrix: (label, rtt_ms, jitter_ms, loss_pct, rate_mbit, payload_bytes, timeout_s)
WAN_MATRIX = (
    ("1ms-0pct-1g", 1.0, 0.2, 0.0, 1000, 1 << 20, 45),
    ("20ms-0.1pct-500m", 20.0, 2.0, 0.1, 500, 512 << 10, 45),
    ("60ms-0.5pct-200m", 60.0, 5.0, 0.5, 200, 256 << 10, 60),
    ("180ms-1pct-100m", 180.0, 10.0, 1.0, 100, 256 << 10, 60),
    ("80ms-3pct-50m", 80.0, 8.0, 3.0, 50, 128 << 10, 75),
    ("300ms-5pct-10m", 300.0, 20.0, 5.0, 10, 64 << 10, 90),
)


def netem_command(dev, rtt_ms, jitter_ms, loss_pct, rate_mbit):
    """Build a half-path tc netem command (applied symmetrically on both ends)."""
    cmd = [
        "tc",
        "qdisc",
        "replace",
        "dev",
        dev,
        "root",
        "netem",
        "limit",
        "4096",
        "delay",
        f"{rtt_ms / 2:.2f}ms",
        f"{jitter_ms / 2:.2f}ms",
        "distribution",
        "normal",
    ]
    if loss_pct > 0:
        cmd.extend(["loss", f"{loss_pct / 2:.3f}%"])
    if rate_mbit > 0:
        cmd.extend(["rate", f"{rate_mbit}mbit"])
    return cmd


def proc_cpu_rss(pid):
    stat = Path(f"/proc/{pid}/stat").read_text().split()
    hz = os.sysconf("SC_CLK_TCK")
    page = os.sysconf("SC_PAGE_SIZE")
    return (
        int(stat[13]) / hz,
        int(stat[14]) / hz,
        round(int(stat[23]) * page / 1048576, 1),
    )


def run_case(client, dest, proc, gateway, peer, label, n, size, direction, limit):
    cu0, cs0, _ = proc_cpu_rss(proc.pid)
    gu0, gs0, _ = proc_cpu_rss(gateway.pid)
    res = sp.run(
        [*client, sys.executable, load.WORKER, "run", dest, str(n), str(size), direction, str(limit)],
        capture_output=True,
        text=True,
        timeout=limit + 15,
        check=True,
    )
    cu1, cs1, c_rss = proc_cpu_rss(proc.pid)
    gu1, gs1, g_rss = proc_cpu_rss(gateway.pid)
    row = json.loads(res.stdout)
    row.update(
        label=label,
        n=n,
        size=size,
        direction=direction,
        client_user_s=round(cu1 - cu0, 3),
        client_sys_s=round(cs1 - cs0, 3),
        client_rss_mb=c_rss,
        gateway_user_s=round(gu1 - gu0, 3),
        gateway_sys_s=round(gs1 - gs0, 3),
        gateway_rss_mb=g_rss,
    )
    row["links"] = {
        i["ifname"]: i["stats64"]["tx"]["dropped"]
        for i in json.loads(load.call(*client, "ip", "-j", "-s", "link"))
    }
    row["udp_rcvbuf_errors"] = {}
    for role, prefix in (("gateway", []), ("client", client), ("peer", peer)):
        if role == "peer" and not prefix:
            continue
        header, counters = [
            line.split()
            for line in load.call(*prefix, "cat", "/proc/net/snmp").decode().splitlines()
            if line.startswith("Udp:")
        ]
        row["udp_rcvbuf_errors"][role] = int(counters[header.index("RcvbufErrors")])
    print(json.dumps(row), flush=True)
    return row


def run(args, root):
    client, dest, proc, gateway, _server, _extra, peer = load.setup(args, root)
    run_case(client, dest, proc, gateway, peer, "warmup", 1, 1 << 20, "down", 20)

    if args.mode in ("all", "throughput"):
        for label, d, sz in (
            ("single-down-100m", "down", 100 << 20),
            ("single-up-100m", "up", 100 << 20),
            ("single-both-50m", "both", 50 << 20),
        ):
            run_case(client, dest, proc, gateway, peer, label, 1, sz, d, 90)

    if args.mode in ("all", "overload"):
        for n in (2048, 4096):
            run_case(client, dest, proc, gateway, peer, f"overload-{n}", n, 65536, "down", 45)
            run_case(client, dest, proc, gateway, peer, f"recovery-{n}", 1, 1 << 20, "down", 20)

    if args.mode in ("all", "wan"):
        for label, rtt, jitter, loss, rate, sz, timeout_s in WAN_MATRIX:
            for prefix, dev in ((client, "uplink"), ([], "host91")):
                load.call(*prefix, *netem_command(dev, rtt, jitter, loss, rate))
            run_case(client, dest, proc, gateway, peer, f"wan-{label}", 4, sz, "both", timeout_s)
        # Simulate brief 2s total blackout and verify fast recovery.
        for prefix, dev in ((client, "uplink"), ([], "host91")):
            load.call(*prefix, "tc", "qdisc", "replace", "dev", dev, "root", "netem", "loss", "100%")
        time.sleep(2.0)
        for prefix, dev in ((client, "uplink"), ([], "host91")):
            load.call(*prefix, "tc", "qdisc", "del", "dev", dev, "root")
        run_case(client, dest, proc, gateway, peer, "wan-blackout-recovery", 1, 1 << 20, "down", 20)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin", type=lambda s: str(Path(s).resolve(strict=True)))
    parser.add_argument("--protocol", choices=load.PROTOCOLS, default="wireguard")
    parser.add_argument("--wg", default="wg")
    parser.add_argument("--mode", choices=["all", "throughput", "overload", "wan"], default="all")
    args = parser.parse_args()
    args.suite = "smoke"
    args.minutes = 1
    if os.getpid() != 1 or [i["ifname"] for i in json.loads(load.call("ip", "-j", "link"))] != ["lo"]:
        sys.exit("Refusing to modify existing network. Use unshare -nmpf --mount-proc --kill-child")
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    resource.setrlimit(resource.RLIMIT_NOFILE, (min(16384, hard), hard))
    with tempfile.TemporaryDirectory() as root:
        run(args, root)
