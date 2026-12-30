"""Five-protocol weak-network matrix and six extreme anomaly laboratory runner.

Run inside an isolated Linux network/PID namespace:
    sudo unshare -nmpf --mount-proc --kill-child \
        python3 scripts/vpn/weaknet_lab.py /path/to/bifrost --protocol wireguard --mode all
"""

import argparse
import json
import os
import resource
import socket
import struct
import subprocess as sp
import sys
import tempfile
import threading
import time
from pathlib import Path

import load

# Six-tier weak-network matrix:
# (label, rtt_ms, jitter_ms, loss_pct, rate_mbit, payload_bytes, timeout_s)
WAN_MATRIX = (
    ("lan-1ms-0pct-1g", 1.0, 0.2, 0.0, 1000, 1 << 20, 45),
    ("cn-bb-20ms-0.1pct-500m", 20.0, 2.0, 0.1, 500, 512 << 10, 45),
    ("asia-60ms-0.5pct-200m", 60.0, 5.0, 0.5, 200, 256 << 10, 60),
    ("us-eu-180ms-1pct-100m", 180.0, 10.0, 1.0, 100, 256 << 10, 60),
    ("mobile-80ms-3pct-50m", 80.0, 8.0, 3.0, 50, 128 << 10, 75),
    ("poor-300ms-5pct-10m", 300.0, 20.0, 5.0, 10, 64 << 10, 90),
)

ANOMALY_SCENARIOS = (
    "reorder",
    "burst-loss",
    "bw-drop-recover",
    "blackout-3s",
    "ip-roaming",
    "nat-remap",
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


def reorder_command(dev, rtt_ms=50.0, jitter_ms=10.0, reorder_pct=25.0, corr_pct=50.0, rate_mbit=100):
    """Build a half-path tc netem packet reordering command."""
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
        "reorder",
        f"{reorder_pct:.1f}%",
        f"{corr_pct:.1f}%",
    ]
    if rate_mbit > 0:
        cmd.extend(["rate", f"{rate_mbit}mbit"])
    return cmd


def burst_loss_command(dev, rtt_ms=60.0, jitter_ms=10.0, p_pct=1.5, r_pct=25.0, h_pct=70.0, k_pct=0.1, rate_mbit=100):
    """Build a half-path tc netem Gilbert-Elliott correlated burst-loss command."""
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
        "loss",
        "gemodel",
        f"{p_pct:.2f}%",
        f"{r_pct:.2f}%",
        f"{h_pct:.2f}%",
        f"{k_pct:.2f}%",
    ]
    if rate_mbit > 0:
        cmd.extend(["rate", f"{rate_mbit}mbit"])
    return cmd


def nft_snat_rules(dev, ip_addr, port_start, port_end, drop_old_range=None):
    """Render an nftables script that maps outbound ports and optionally drops stale ports."""
    lines = [
        "table ip natlab {",
        "  chain post {",
        "    type nat hook postrouting priority srcnat; policy accept;",
        f'    oifname "{dev}" meta l4proto udp snat to {ip_addr}:{port_start}-{port_end} random',
        f'    oifname "{dev}" meta l4proto tcp snat to {ip_addr}:{port_start}-{port_end} random',
        "  }",
    ]
    if drop_old_range is not None:
        old_start, old_end = drop_old_range
        lines.extend(
            [
                "  chain raw_in {",
                "    type filter hook prerouting priority raw; policy accept;",
                f'    iifname "{dev}" udp dport {old_start}-{old_end} drop',
                f'    iifname "{dev}" tcp dport {old_start}-{old_end} drop',
                "  }",
            ]
        )
    lines.append("}")
    return "\n".join(lines) + "\n"


def conntrack_flush_message(family=socket.AF_INET):
    """Build a raw AF_NETLINK NFNL_SUBSYS_CTNETLINK IPCTNL_MSG_CT_DELETE flush message."""
    nlmsg_type = (1 << 8) | 2  # (NFNL_SUBSYS_CTNETLINK << 8) | IPCTNL_MSG_CT_DELETE
    nlmsg_flags = 0x0001 | 0x0004  # NLM_F_REQUEST | NLM_F_ACK
    return struct.pack("=IHHIIBBH", 20, nlmsg_type, nlmsg_flags, 1, 0, family, 0, 0)


def flush_conntrack_in_ns(prefix):
    """Flush IPv4 conntrack entries inside the namespace selected by prefix."""
    script = (
        "import socket, struct; "
        "s = socket.socket(socket.AF_NETLINK, socket.SOCK_RAW, 12); "
        "s.bind((0, 0)); "
        "s.send(struct.pack('=IHHIIBBH', 20, (1<<8)|2, 5, 1, 0, socket.AF_INET, 0, 0)); "
        "resp = s.recv(4096); "
        "err = struct.unpack('=IHHIIi', resp[:20])[5]; "
        "assert err == 0, f'ct flush failed: {err}'"
    )
    load.call(*prefix, sys.executable, "-c", script)


def clear_netem(client):
    for prefix, dev in ((client, "uplink"), ([], "host91")):
        sp.run([*prefix, "tc", "qdisc", "del", "dev", dev, "root"], check=False, stderr=sp.DEVNULL)


def clear_nft(client):
    sp.run([*client, "nft", "delete", "table", "ip", "natlab"], check=False, stderr=sp.DEVNULL)


def apply_nft(client, rules_text):
    clear_nft(client)
    sp.run([*client, "nft", "-f", "-"], input=rules_text.encode(), check=True)


def proc_cpu_rss(pid):
    stat = Path(f"/proc/{pid}/stat").read_text().split()
    hz = os.sysconf("SC_CLK_TCK")
    page = os.sysconf("SC_PAGE_SIZE")
    return (
        int(stat[13]) / hz,
        int(stat[14]) / hz,
        round(int(stat[23]) * page / 1048576, 1),
    )


def link_drops(client):
    out = {}
    for item in json.loads(load.call(*client, "ip", "-j", "-s", "link")):
        out[item["ifname"]] = {
            "tx_dropped": item["stats64"]["tx"]["dropped"],
            "rx_dropped": item["stats64"]["rx"]["dropped"],
        }
    return out


def udp_rcvbuf_errors(client, peer):
    res = {}
    for role, prefix in (("gateway", []), ("client", client), ("peer", peer)):
        if role == "peer" and not prefix:
            continue
        header, counters = [
            line.split()
            for line in load.call(*prefix, "cat", "/proc/net/snmp").decode().splitlines()
            if line.startswith("Udp:")
        ]
        res[role] = int(counters[header.index("RcvbufErrors")])
    return res


def run_case(client, dest, proc, gateway, peer, protocol, label, n, size, direction, limit, extra=None):
    cu0, cs0, _ = proc_cpu_rss(proc.pid)
    gu0, gs0, _ = proc_cpu_rss(gateway.pid)
    drops0 = link_drops(client)
    rcv0 = udp_rcvbuf_errors(client, peer)
    res = sp.run(
        [*client, sys.executable, load.WORKER, "run", dest, str(n), str(size), direction, str(limit)],
        capture_output=True,
        text=True,
        timeout=limit + 20,
        check=True,
    )
    cu1, cs1, c_rss = proc_cpu_rss(proc.pid)
    gu1, gs1, g_rss = proc_cpu_rss(gateway.pid)
    drops1 = link_drops(client)
    rcv1 = udp_rcvbuf_errors(client, peer)
    row = json.loads(res.stdout)
    row.update(
        protocol=protocol,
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
        link_drops_delta={
            k: {
                "tx": drops1[k]["tx_dropped"] - drops0.get(k, {}).get("tx_dropped", 0),
                "rx": drops1[k]["rx_dropped"] - drops0.get(k, {}).get("rx_dropped", 0),
            }
            for k in drops1
        },
        udp_rcvbuf_errors_delta={
            k: rcv1[k] - rcv0.get(k, 0) for k in rcv1
        },
    )
    if extra:
        row.update(extra)
    print(json.dumps(row), flush=True)
    return row


def probe_recovery(client, dest, limit=55.0):
    res = sp.run(
        [*client, sys.executable, load.WORKER, "probe", dest, str(limit)],
        capture_output=True,
        text=True,
        timeout=limit + 15,
        check=True,
    )
    return json.loads(res.stdout)


def upgrade_to_slash24(client):
    """Expand host91/uplink from /30 to /24 so client roaming can switch to 192.168.91.3."""
    sp.run(["ip", "addr", "replace", "192.168.91.1/24", "dev", "host91"], check=True)
    sp.run(["ip", "addr", "del", "192.168.91.1/30", "dev", "host91"], check=False, stderr=sp.DEVNULL)
    sp.run([*client, "ip", "addr", "replace", "192.168.91.2/24", "dev", "uplink"], check=True)
    sp.run([*client, "ip", "addr", "del", "192.168.91.2/30", "dev", "uplink"], check=False, stderr=sp.DEVNULL)


def run_bw_drop_recover(client, dest, proc, gateway, peer, protocol):
    """Step bandwidth 200mbit -> 5mbit -> 200mbit mid-flight and measure recovery."""
    for prefix, dev in ((client, "uplink"), ([], "host91")):
        load.call(*prefix, *netem_command(dev, 20.0, 2.0, 0.0, 200))
    pre = run_case(client, dest, proc, gateway, peer, protocol, "anomaly-bw-pre-200m", 2, 4 << 20, "down", 30)

    def step_bandwidth():
        time.sleep(0.25)
        for prefix, dev in ((client, "uplink"), ([], "host91")):
            load.call(*prefix, *netem_command(dev, 20.0, 2.0, 0.0, 5))
        time.sleep(2.5)
        for prefix, dev in ((client, "uplink"), ([], "host91")):
            load.call(*prefix, *netem_command(dev, 20.0, 2.0, 0.0, 200))

    shaper = threading.Thread(target=step_bandwidth, daemon=True)
    shaper.start()
    mid = run_case(client, dest, proc, gateway, peer, protocol, "anomaly-bw-mid-step", 2, 8 << 20, "down", 45)
    shaper.join(timeout=10)

    # Ensure link is restored to 200mbit, then verify full bandwidth recovery.
    for prefix, dev in ((client, "uplink"), ([], "host91")):
        load.call(*prefix, *netem_command(dev, 20.0, 2.0, 0.0, 200))
    post = run_case(
        client,
        dest,
        proc,
        gateway,
        peer,
        protocol,
        "anomaly-bw-drop-recover",
        2,
        4 << 20,
        "down",
        30,
        extra={
            "pre_mbps": pre["mbps"],
            "mid_mbps": mid["mbps"],
            "mid_errors": mid["errors"],
        },
    )
    clear_netem(client)
    return pre, mid, post


def run_blackout_3s(client, dest, proc, gateway, peer, protocol):
    """Inject 3.0s 100% packet loss with active traffic, then measure recovery latency & throughput."""
    for prefix, dev in ((client, "uplink"), ([], "host91")):
        load.call(*prefix, *netem_command(dev, 20.0, 2.0, 0.0, 200))
    # Keep an active probe attempting traffic during the blackout.
    for prefix, dev in ((client, "uplink"), ([], "host91")):
        load.call(*prefix, "tc", "qdisc", "replace", "dev", dev, "root", "netem", "loss", "100%")
    inflight = sp.Popen(
        [*client, sys.executable, load.WORKER, "probe", dest, "2.5"],
        stdout=sp.PIPE,
        stderr=sp.DEVNULL,
    )
    time.sleep(3.0)
    inflight.wait(timeout=5)
    for prefix, dev in ((client, "uplink"), ([], "host91")):
        load.call(*prefix, *netem_command(dev, 20.0, 2.0, 0.0, 200))
    rec = probe_recovery(client, dest, limit=30.0)
    row = run_case(
        client,
        dest,
        proc,
        gateway,
        peer,
        protocol,
        "anomaly-blackout-3s",
        1,
        1 << 20,
        "down",
        25,
        extra={"recovery": rec},
    )
    clear_netem(client)
    return row


def run_ip_roaming(client, dest, proc, gateway, peer, protocol):
    """Switch client uplink source IP from 192.168.91.2 to 192.168.91.3 and measure recovery."""
    clear_netem(client)
    clear_nft(client)
    upgrade_to_slash24(client)
    load.call(*client, "sysctl", "-q", "-w", "net.ipv4.conf.uplink.promote_secondaries=1")
    _ = probe_recovery(client, dest, limit=10.0)
    load.call(*client, "ip", "addr", "add", "192.168.91.3/24", "dev", "uplink")
    load.call(*client, "ip", "addr", "del", "192.168.91.2/24", "dev", "uplink")
    addrs = json.loads(load.call(*client, "ip", "-j", "-4", "addr", "show", "dev", "uplink"))
    locals_v4 = [a["local"] for a in addrs[0].get("addr_info", [])]
    if locals_v4 != ["192.168.91.3"]:
        raise RuntimeError(f"Expected uplink IP ['192.168.91.3'], got {locals_v4}")
    rec = probe_recovery(client, dest, limit=55.0)
    row = run_case(
        client,
        dest,
        proc,
        gateway,
        peer,
        protocol,
        "anomaly-ip-roaming",
        1,
        1 << 20,
        "down",
        25,
        extra={"recovery": rec},
    )
    return row


def run_nat_remap(client, dest, proc, gateway, peer, protocol):
    """Force NAT port remapping (30000-34999 -> 45000-49999) + conntrack flush + old-port drop."""
    clear_netem(client)
    # Detect current uplink IPv4 address.
    addrs = json.loads(load.call(*client, "ip", "-j", "-4", "addr", "show", "dev", "uplink"))
    cur_ip = addrs[0]["addr_info"][0]["local"]
    apply_nft(client, nft_snat_rules("uplink", cur_ip, 20000, 24999))
    flush_conntrack_in_ns(client)
    # Warm active session behind initial NAT mapping 30000-34999.
    pre_rec = probe_recovery(client, dest, limit=25.0)
    # Now invalidate NAT mapping: shift SNAT pool + drop stale return ports + flush conntrack.
    apply_nft(
        client,
        nft_snat_rules("uplink", cur_ip, 25000, 29999, drop_old_range=(20000, 24999)),
    )
    flush_conntrack_in_ns(client)
    rec = probe_recovery(client, dest, limit=55.0)
    row = run_case(
        client,
        dest,
        proc,
        gateway,
        peer,
        protocol,
        "anomaly-nat-remap",
        1,
        1 << 20,
        "down",
        25,
        extra={"pre_nat_recovery": pre_rec, "recovery": rec},
    )
    clear_nft(client)
    return row


def run(args, root):
    client, dest, proc, gateway, _server, _extra, peer = load.setup(args, root)
    run_case(client, dest, proc, gateway, peer, args.protocol, "warmup", 1, 1 << 20, "down", 20)

    if args.mode in ("all", "matrix"):
        for label, rtt, jitter, loss, rate, sz, timeout_s in WAN_MATRIX:
            for prefix, dev in ((client, "uplink"), ([], "host91")):
                load.call(*prefix, *netem_command(dev, rtt, jitter, loss, rate))
            run_case(client, dest, proc, gateway, peer, args.protocol, f"wan-{label}", 4, sz, "both", timeout_s)
        clear_netem(client)

    if args.mode in ("all", "anomalies"):
        selected = (
            [s.strip() for s in args.scenarios.split(",") if s.strip()]
            if args.scenarios
            else list(ANOMALY_SCENARIOS)
        )
        for scenario in selected:
            if scenario == "reorder":
                for prefix, dev in ((client, "uplink"), ([], "host91")):
                    load.call(*prefix, *reorder_command(dev))
                run_case(client, dest, proc, gateway, peer, args.protocol, "anomaly-reorder", 4, 256 << 10, "both", 60)
                clear_netem(client)
            elif scenario == "burst-loss":
                for prefix, dev in ((client, "uplink"), ([], "host91")):
                    load.call(*prefix, *burst_loss_command(dev))
                run_case(client, dest, proc, gateway, peer, args.protocol, "anomaly-burst-loss", 4, 256 << 10, "both", 75)
                clear_netem(client)
            elif scenario == "bw-drop-recover":
                run_bw_drop_recover(client, dest, proc, gateway, peer, args.protocol)
            elif scenario == "blackout-3s":
                run_blackout_3s(client, dest, proc, gateway, peer, args.protocol)
            elif scenario == "ip-roaming":
                run_ip_roaming(client, dest, proc, gateway, peer, args.protocol)
            elif scenario == "nat-remap":
                run_nat_remap(client, dest, proc, gateway, peer, args.protocol)
            else:
                raise ValueError(f"Unknown anomaly scenario: {scenario}")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin", type=lambda s: str(Path(s).resolve(strict=True)))
    parser.add_argument("--protocol", choices=load.PROTOCOLS, default="wireguard")
    parser.add_argument("--wg", default="wg")
    parser.add_argument("--mode", choices=["all", "matrix", "anomalies"], default="all")
    parser.add_argument(
        "--scenarios",
        default="",
        help="Optional comma-separated subset of anomalies: " + ",".join(ANOMALY_SCENARIOS),
    )
    args = parser.parse_args()
    args.suite = "smoke"
    args.minutes = 1
    if os.getpid() != 1 or [i["ifname"] for i in json.loads(load.call("ip", "-j", "link"))] != ["lo"]:
        sys.exit("Refusing to modify existing network. Use unshare -nmpf --mount-proc --kill-child")
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    resource.setrlimit(resource.RLIMIT_NOFILE, (min(16384, hard), hard))
    with tempfile.TemporaryDirectory() as root:
        run(args, root)
