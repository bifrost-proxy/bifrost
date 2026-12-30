"""Linux VM only. Run under unshare as described in human_tests/vpn-load.md."""

import argparse
import gzip
import json
import os
import resource
import subprocess as sp
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

PROTOCOLS = ("wireguard", "hysteria2", "tuic", "trojan", "ss")
PUBLIC = "192.0.2.33"
WORKER = str(Path(__file__).with_name("load_io.py").resolve())


def call(*args, **kwargs):
    return sp.run(args, check=True, stdout=sp.PIPE, timeout=30, **kwargs).stdout


def ns(index):
    proc = sp.Popen(["unshare", "-n", "sleep", "infinity"])
    for _ in range(100):
        if os.readlink(f"/proc/{proc.pid}/ns/net") != os.readlink("/proc/self/ns/net"):
            break
        time.sleep(0.01)
    else:
        raise RuntimeError("network namespace creation failed")
    prefix = ["nsenter", "-t", str(proc.pid), "-n", "--"]
    host = f"host{index}"
    call(
        "ip",
        "link",
        "add",
        host,
        "type",
        "veth",
        "peer",
        "name",
        "uplink",
        "netns",
        str(proc.pid),
    )
    call("ip", "addr", "add", f"192.168.{index}.1/30", "dev", host)
    call("ip", "link", "set", host, "up")
    call(*prefix, "ip", "link", "set", "lo", "up")
    call(*prefix, "ip", "addr", "add", f"192.168.{index}.2/30", "dev", "uplink")
    call(*prefix, "ip", "link", "set", "uplink", "up")
    return prefix


def wait_for(test, proc):
    for _ in range(200):
        if proc.poll() is not None:
            raise RuntimeError("subprocess stopped")
        if test():
            return
        time.sleep(0.1)
    raise TimeoutError("service not ready")


def devices():
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
        "http://127.0.0.1:62310/_bifrost/api/policy/devices", timeout=2
    ) as r:
        return json.load(r)


def listening():
    try:
        return len(devices()["listeners"]) == 5
    except OSError:
        return False


def setup(args, root):
    os.chdir(root)
    os.environ.update(
        HOME=root,
        BIFROST_DISABLE_TRAY="1",
        BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
        BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
        BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1",
        BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL='{"rules":[]}',
        BIFROST_DATA_DIR=root + "/server",
    )
    call("ip", "link", "set", "lo", "up")
    call("ip", "addr", "add", PUBLIC + "/32", "dev", "lo")
    client = ns(91)
    start = "--log-level warn --log-output console start --port 62310 --host 127.0.0.1 --access-mode local_only --no-system-proxy --no-intercept --skip-cert-check --vpn --vpn-bind 0.0.0.0 --https 62311 --wireguard-port 62312 --tuic-port 62313 --hysteria2-port 62314 --ss-port 62315 --trojan-port 62316"
    gateway = sp.Popen([args.bin, *start.split()], stdout=sys.stderr)
    wait_for(listening, gateway)

    def device(*cmd):
        call(args.bin, "--port", "62310", "device", *cmd)

    protocol = args.protocol
    name = protocol + ".bpf"
    host = "192.168.91.1"
    dest = PUBLIC
    peer = []
    mode = "global"
    if protocol == "wireguard":
        mode = "private"
        peer = ns(92)
        device(
            "add",
            "seed",
            "--private",
            "--via-proxy",
            "--host",
            host,
            "--export",
            "seed.bpf",
        )
        device("add", "source", "--private", "--host", host, "--export", name)
        device("add", "receiver", "--private", "--system-interface")
        device(
            "export", "receiver", "--host", "192.168.92.1", "--output", "receiver.bpf"
        )
        device("allow", "source", "receiver", "--tcp", "47801", "--udp", "47805")
        raw = gzip.decompress(Path("receiver.bpf").read_bytes()[2:])
        endpoint = json.JSONDecoder().raw_decode(
            raw[raw.index(b"{") :].decode(errors="replace")
        )[0]["endpoints"][0]
        dest = endpoint["address"][0].split("/")[0]
        call(*peer, "ip", "link", "add", "benchwg", "type", "wireguard")
        call(
            *peer,
            args.wg,
            "set",
            "benchwg",
            "private-key",
            "/dev/stdin",
            "peer",
            endpoint["peers"][0]["public_key"],
            "endpoint",
            "192.168.92.1:62312",
            "allowed-ips",
            "10.77.0.0/24",
            "persistent-keepalive",
            "2",
            input=(endpoint["private_key"] + "\n").encode(),
        )
        call(*peer, "ip", "addr", "add", dest + "/24", "dev", "benchwg")
        call(*peer, "ip", "link", "set", "benchwg", "mtu", "1280", "up")
    else:
        device(
            "add", "source", "--protocol", protocol, "--host", host, "--export", name
        )
    server = sp.Popen([*peer, sys.executable, WORKER, "serve", dest])
    os.environ["BIFROST_DATA_DIR"] = root + "/client"
    vpn = [*client, args.bin, "vpn"]
    call(*vpn, "import", root + "/" + name)
    proc = sp.Popen(
        [*vpn, "connect", protocol, "--mode", mode, "--outbound-only"],
        stdout=sys.stderr,
    )

    def routed():
        result = sp.run(
            [*client, "ip", "-j", "route", "get", dest], capture_output=True
        )
        return result.returncode == 0 and json.loads(result.stdout)[0]["dev"] not in (
            "lo",
            "uplink",
        )

    wait_for(routed, proc)
    time.sleep(1)
    print(call(*client, "ip", "route", "get", dest).decode(), file=sys.stderr)
    return client, dest, proc, gateway, server


def run(args, root):
    client, dest, proc, gateway, server = setup(args, root)

    def bench(n, size, direction="down", label="bulk", limit=20):
        result = sp.run(
            [
                *client,
                sys.executable,
                WORKER,
                "run",
                dest,
                str(n),
                str(size),
                direction,
                str(limit),
            ],
            capture_output=True,
            timeout=limit + 10,
            check=True,
        )
        row = json.loads(result.stdout)
        row.update(
            protocol=args.protocol, label=label, n=n, size=size, direction=direction
        )
        for p, role in ((proc, "client"), (gateway, "gateway")):
            stat = Path(f"/proc/{p.pid}/stat").read_text().split()
            row[role + "_rss_mb"] = round(
                int(stat[23]) * os.sysconf("SC_PAGE_SIZE") / 1048576, 1
            )
            row[role + "_cpu_s"] = round(
                sum(map(int, stat[13:15])) / os.sysconf("SC_CLK_TCK"), 2
            )
        status = json.loads(call(*client, args.bin, "vpn", "status"))
        row["plane"] = status.get("data_plane", {})
        row["peers"] = [
            item["wireguard_status"].get("data_plane", {})
            for item in devices()["rows"]
            if (item.get("wireguard_status") or {}).get("online")
        ]
        print(json.dumps(row), flush=True)

    bench(1, 1048576, "down", "warmup")
    if args.suite == "smoke":
        return
    if args.suite == "wan":
        # Test latency and random loss separately so their effects are attributable.
        for delay, loss in [(ms, 0) for ms in (1, 20, 50, 100, 200)] + [
            (20, pct) for pct in (0.1, 1, 3, 5)
        ]:
            for prefix, dev in ((client, "uplink"), ([], "host91")):
                call(
                    *prefix,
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
                    f"{delay / 2}ms",
                    "loss",
                    f"{loss}%",
                )
            bench(4, 262144, "both", f"rtt{delay}-loss{loss}", 45)
        for prefix, dev in ((client, "uplink"), ([], "host91")):
            call(*prefix, "tc", "qdisc", "del", "dev", dev, "root")
        bench(1, 1048576, "down", "recovery")
        return
    for n in (1, 8, 32, 64, 128, 256, 512, 1024):
        bench(n, max(65536, 33554432 // n))
    for direction in ("up", "both", "down"):
        bench(1, 100 * 1048576, direction)
        bench(32, 2 * 1048576, direction)
    bench(1, 1048576, "down", "recovery")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("bin", type=lambda s: str(Path(s).resolve(strict=True)))
    parser.add_argument("protocol", choices=PROTOCOLS)
    parser.add_argument("--wg", default="wg")
    parser.add_argument("--suite", choices=["smoke", "bulk", "wan"], default="bulk")
    args = parser.parse_args()
    if "/" in args.wg:
        args.wg = str(Path(args.wg).resolve(strict=True))
    if os.getpid() != 1 or [
        i["ifname"] for i in json.loads(call("ip", "-j", "link"))
    ] != ["lo"]:
        sys.exit(
            "Refusing to modify existing network. Use unshare -nmpf --mount-proc --kill-child"
        )
    soft, hard = resource.getrlimit(resource.RLIMIT_NOFILE)
    resource.setrlimit(resource.RLIMIT_NOFILE, (min(16384, hard), hard))
    with tempfile.TemporaryDirectory() as root:
        run(args, root)
