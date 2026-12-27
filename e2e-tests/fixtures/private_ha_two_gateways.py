#!/usr/bin/env python3
"""Opt-in two real Bifrost gateway processes with persistent local etcd.
Uses official sing-box userspace WG endpoints; explicit reconnect, not VIP.
No external network, system TUN, production endpoints or credentials.
"""
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import urllib.request
from urllib.parse import urlsplit

sys.path.insert(0, str(Path(__file__).resolve().parent.parent / "tests"))

from test_private_cross_protocol import (
    A_IP, B_IP, check_config, make_echo, online, private_probe, seed, uuid4, write_config,
)
from test_sing_box_encrypted import HOST, ROOT, free_port, running, probe


def ready(port):
    try:
        opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))
        with opener.open(f"http://{HOST}:{port}/ready", timeout=.3) as response:
            return response.status == 200
    except OSError:
        return False


def eventually(predicate, label, seconds=40):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if predicate():
            return
        time.sleep(.05)
    raise AssertionError(label)


@contextmanager
def gateway(folder, binary, env, admin):
    command = [
        binary, "--log-level", "info", "--log-output", "console,file",
        "start", "--port", str(admin), "--host", HOST, "--access-mode", "local_only",
        "--no-system-proxy", "--no-intercept", "--skip-cert-check",
        "--rules-file", str(folder / "rules.txt"),
    ]
    clean = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
    clean.update(env, BIFROST_DATA_DIR=str(folder / "data"), BIFROST_DISABLE_TRAY="1",
                 BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
                 BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1",
                 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1")
    with tempfile.TemporaryFile() as log:
        p = subprocess.Popen(command, cwd=folder, env=clean, stdout=log, stderr=log)
        try:
            yield p
            assert p.poll() is None, "gateway exited"
        finally:
            if p.poll() is None:
                p.send_signal(signal.SIGCONT)
                p.terminate()
                try:
                    p.wait(timeout=5)
                except subprocess.TimeoutExpired:
                    p.kill()
                    p.wait()


def clients(folder, sb, receiver, source_key, gateway_port, allowed, denied, alloc):
    result = []
    for index, ip in enumerate((A_IP, B_IP)):
        endpoint = json.loads(json.dumps(receiver))
        endpoint["address"] = [ip + "/32"]
        endpoint["private_key"] = source_key if index == 0 else receiver["private_key"]
        endpoint["peers"][0]["port"] = gateway_port
        socks, path = alloc(), folder / f"peer-{index}.json"
        config = {
            "inbounds": [dict(type="socks", listen=HOST, listen_port=socks)],
            "endpoints": [endpoint],
            "outbounds": [{"type": "direct", "tag": "echo"}],
            "route": {
                "rules": [
                    # sing-box maps its own WireGuard address to loopback
                    # before route matching (v1.14.11). L3 preserves the
                    # authenticated remote member IP, unlike L4 NAT.
                    {"inbound": ["private-peer"], "ip_cidr": [HOST + "/32"],
                     "source_ip_cidr": [(B_IP if index == 0 else A_IP) + "/32"],
                     "port": [allowed[0], denied[0]], "action": "route", "outbound": "echo"},
                    {"inbound": ["private-peer"], "action": "reject"},
                ],
                "final": "private-peer",
            },
        }
        write_config(path, config)
        check_config(sb, path)
        result.append((socks, path))
    return result


def activate(stack, folder, sb, configs, admin, ids):
    for socks, path in configs:
        stack.enter_context(running(folder, [sb, "run", "-c", path], socks))
    for (socks, _), identity in zip(configs, ids):
        probe(socks, False, False, "IPv4", False, ipv4_target="192.0.2.33")
        online(admin, identity)


def run(folder, binary, sb, admin_bin):
    endpoint = os.environ["BIFROST_HA_TEST_URL"]
    assert urlsplit(endpoint).hostname == HOST and urlsplit(endpoint).scheme == "https"
    with ExitStack() as stack:
        allowed, denied = make_echo(stack), make_echo(stack)
        folders = [folder / "g0", folder / "g1"]
        for f in folders:
            f.mkdir(mode=0o700)
        base, src, dst, _, receiver = seed(folders[0], sb, [allowed[0]], [allowed[0]])
        shutil.copytree(folders[0] / "data", folders[1] / "data")
        source_key = json.loads((folders[0] / "data/devices.json").read_text())["rows"][src]["secret"]
        ports = {allowed[0], denied[0]}
        def alloc():
            while (p := free_port()) in ports:
                pass
            ports.add(p)
            return p
        network = uuid4()
        confs, exports, admins, health, peer_configs, envs = [], [], [], [], [], []
        for f in folders:
            env = dict(base)
            for k in env:
                if k.endswith("_LISTEN"):
                    env[k] = f"{HOST}:{alloc()}"
            rules = f / "rules.txt"
            rules.write_text((ROOT / "e2e-tests/rules/udp_tunnels/loopback.txt").read_text()
                             + f"\n{B_IP} host://{HOST}\n")
            config = dict(
                mode="active_standby", network_id=network, gateway_id=uuid4(),
                etcd_origin=endpoint, etcd_cluster_id=os.environ["BIFROST_HA_TEST_CLUSTER_ID"],
                etcd_ca_file=os.environ["BIFROST_HA_TEST_CA"],
                etcd_client_cert_file=os.environ["BIFROST_HA_TEST_CERT"],
                etcd_client_key_file=os.environ["BIFROST_HA_TEST_KEY"],
                etcd_auth_token_file=os.environ["BIFROST_HA_TEST_TOKEN_FILE"],
                credential_commitment_key_file=os.environ["BIFROST_HA_TEST_COMMITMENT_KEY_FILE"],
                lease_ttl_seconds=12, renewal_interval_seconds=1, request_timeout_ms=500,
            )
            cp, export = f / "ha-admin.json", f / "snapshot.json"
            write_config(cp, config)
            confs.append(cp)
            exports.append(export)
            admins.append(alloc())
            health.append(alloc())
            env.update(BIFROST_PRIVATE_NETWORK_HA_CONFIG=json.dumps(config),
                       BIFROST_PRIVATE_NETWORK_HA_SNAPSHOT_EXPORT=str(export),
                       BIFROST_PRIVATE_NETWORK_HA_READY_LISTEN=f"{HOST}:{health[-1]}")
            peer_configs.append(clients(f, sb, receiver, source_key,
                int(env["BIFROST_WIREGUARD_LISTEN"].rsplit(":", 1)[1]), allowed, denied, alloc))
            envs.append(env)
        proc0 = stack.enter_context(gateway(folders[0], binary, envs[0], admins[0]))
        eventually(lambda: exports[0].is_file(), "g0 export")
        assert not ready(health[0])
        subprocess.run([admin_bin, "initialize", confs[0], exports[0]], check=True, timeout=10)
        eventually(lambda: ready(health[0]), "g0 ready")
        _proc1 = stack.enter_context(gateway(folders[1], binary, envs[1], admins[1]))
        eventually(lambda: exports[1].is_file(), "g1 export")
        assert exports[0].read_bytes() == exports[1].read_bytes(), "different canonical snapshots"
        assert not ready(health[1])
        with ExitStack() as old:
            activate(old, folders[0], sb, peer_configs[0], admins[0], (src, dst))
            for udp in (False, True):
                private_probe(peer_configs[0][0][0], B_IP, allowed, udp)
                private_probe(peer_configs[0][0][0], B_IP, denied, udp, reject=True)
            proc0.send_signal(signal.SIGSTOP)
            try:
                eventually(lambda: ready(health[1]), "g1 natural failover")
                proc0.send_signal(signal.SIGCONT)
                eventually(lambda: not ready(health[0]), "old gateway fenced")
                assert ready(health[1])
                for udp in (False, True):
                    private_probe(peer_configs[0][0][0], B_IP, allowed, udp, reject=True)
                with ExitStack() as new:
                    activate(new, folders[1], sb, peer_configs[1], admins[1], (src, dst))
                    for udp in (False, True):
                        private_probe(peer_configs[1][0][0], B_IP, allowed, udp)
                        private_probe(peer_configs[1][0][0], B_IP, denied, udp, reject=True)
                    assert ready(health[1]) and not ready(health[0])
            finally:
                proc0.send_signal(signal.SIGCONT)
        print("PASS two real gateway processes: natural lease takeover, old peer denial, new WG TCP/UDP ACL")


if __name__ == "__main__":
    assert __debug__, "run without -O"
    with tempfile.TemporaryDirectory(prefix=".bifrost-ha-two-", dir=ROOT) as d:
        run(Path(d), Path(os.environ["BIFROST_BIN"]).resolve(),
            Path(os.environ["SING_BOX_BIN"]).resolve(),
            Path(os.environ["BIFROST_HA_ADMIN_BIN"]).resolve())
