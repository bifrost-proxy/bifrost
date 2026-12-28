#!/usr/bin/env python3
"""Opt-in device lifecycle, sing-box file and tunnel refresh interop. Loopback only."""
import base64
from contextlib import contextmanager
import gzip
import json
import os
from pathlib import Path
import secrets
import subprocess
import tempfile
import time
import urllib.request
import uuid

from test_sing_box_encrypted import ROOT, HOST, bifrost, free_port, running, running_profile, probe
from test_udp_tunnels import pair

PROTOCOLS = ["tuic", "hysteria2", "wireguard", "trojan", "ss"]


def listeners(sb):
    ports = set()
    while len(ports) < 5:
        ports.add(free_port())
    server, peer = pair(sb), pair(sb)
    env = {f"BIFROST_{p.upper()}_LISTEN": f"{HOST}:{ports.pop()}" for p in PROTOCOLS}
    for p in ("TUIC", "HYSTERIA2", "TROJAN"):
        env[f"BIFROST_{p}_NAME"] = HOST
        env[f"BIFROST_{p}_USERS"] = json.dumps({str(uuid.uuid4()): secrets.token_hex(24)})
    env.update(BIFROST_WIREGUARD_PRIVATE_KEY=server[0], BIFROST_WIREGUARD_PEER_PUBLIC_KEY=peer[1],
               BIFROST_WIREGUARD_PEER_IPS="10.77.0.2", BIFROST_SS_METHOD="2022-blake3-aes-128-gcm",
               BIFROST_SS_PASSWORD=base64.b64encode(os.urandom(16)).decode(),
               BIFROST_SS_USERS=json.dumps({"initial": base64.b64encode(os.urandom(16)).decode()}))
    return env


def api(port, action=None, **args):
    url = f"http://{HOST}:{port}/_bifrost/api/policy/devices"
    data = None if action is None else json.dumps(dict(action=action, **args)).encode()
    req = urllib.request.Request(url, data, {"Content-Type": "application/json"})
    with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=5) as r:
        assert r.headers["Cache-Control"] == "no-store"
        return json.load(r)


def wait_for_listeners(admin):
    """The admin socket can accept requests before VPN listeners register."""
    deadline = time.monotonic() + 10
    while True:
        active = sorted(row["protocol"] for row in api(admin)["listeners"])
        if active == sorted(PROTOCOLS):
            return
        if time.monotonic() >= deadline:
            raise AssertionError(f"Expected all five listeners, got {active}")
        time.sleep(0.05)


def verify_file(bundle):
    raw = base64.b64decode(bundle["bpf"])
    assert raw[:2] == bytes([3, 1])
    data = gzip.decompress(raw[2:])
    assert data.endswith(b"}") and json.loads(data[data.index(b"{"):]) == bundle["config"]
    frames = [base64.b64decode(s) for s in bundle["frames"]]
    payload = b"".join(f[20:] for f in frames)[:int.from_bytes(frames[0][12:16], "little")]
    assert payload.endswith(raw) and len(frames) > 1
    if decoder := os.environ.get("SING_BOX_QRS_DECODER"):
        assert subprocess.check_output([decoder], input="\n".join(bundle["frames"][::-1]).encode()) == raw


@contextmanager
def lifecycle_diagnostics(label, process):
    """Report bounded categories from isolated processes only on failure.

    Profiles include credentials; never print a raw log line, configuration
    or account ID. Match only fixed categories and synthetic fixture IPs.
    """
    with process as log:
        try:
            yield log
        except Exception:
            try:
                size = os.fstat(log.fileno()).st_size
                tail = os.pread(log.fileno(), min(size, 65536), max(0, size - 65536))
                patterns = (
                    "authentication failed", "invalid packet",
                    "connection refused", "network is unreachable", "no route to host",
                    "connection reset", "context canceled", "context deadline exceeded",
                    "i/o timeout", "timed out", "connection closed", "closed stream",
                    "handshake did not complete", "handshake failed", "handshake timeout",
                    "handshake", "outbound connection", "inbound connection", "packet connection",
                    "manager: connection", "relay stopped", "failed", "error",
                )
                addresses = (HOST, "192.0.2.33", "10.77.0.")
                print(f"FAIL lifecycle diagnostic: {label}", flush=True)
                for line in tail.decode(errors="replace").splitlines()[-160:]:
                    pattern = next((p for p in patterns if p in line.lower()), None)
                    if pattern:
                        ip = next((ip for ip in addresses if ip in line), "")
                        print(f"  {pattern} {ip}".rstrip(), flush=True)
            except Exception as error:
                print(f"FAIL lifecycle diagnostic unavailable: {type(error).__name__}", flush=True)
            raise


def test_protocol(folder, sb, admin, protocol):
    def change(action, **args):
        return api(admin, action, revision=api(admin)["revision"], **args)

    rows = change("create", name="测试 " + protocol, protocol=protocol, target="auto")["rows"]
    device = next(r for r in rows if r["managed"] and r["protocol"] == protocol)
    uid = device["id"]

    def wireguard_observation(stage):
        if protocol != "wireguard":
            return
        try:
            row = next(r for r in api(admin)["rows"] if r["id"] == uid)
            status = row.get("wireguard_status") or {}
            safe = {key: status.get(key) for key in (
                "online", "last_handshake", "reconnects", "endpoint_changes",
            )}
            print(f"WG readiness {stage}: {json.dumps(safe, sort_keys=True)}", flush=True)
        except Exception as error:
            # Diagnostics must never mask the original interop failure.
            print(f"WG readiness {stage}: unavailable ({type(error).__name__})", flush=True)

    def lifecycle_probe(stage, socks, udp, reject, target):
        kind = "UDP" if udp else "TCP"
        print(f"STAGE {protocol}/{stage}/{kind} target={target} reject={reject}", flush=True)
        wireguard_observation(f"{stage}/{kind}/before")
        try:
            probe(socks, udp, reject, "IPv4", False, ipv4_target=target)
        except Exception:
            wireguard_observation(f"{stage}/{kind}/failed")
            raise
        wireguard_observation(f"{stage}/{kind}/after")

    assert "password" not in json.dumps(rows) and "secret" not in json.dumps(rows)
    bundle = change("export", id=uid, host=HOST)
    verify_file(bundle)
    cfg = bundle["config"]
    assert cfg["route"]["final"] == "DIRECT" and len(cfg["route"]["rule_set"]) == 15
    cfg_path = folder / "client.json"
    cfg_path.write_text(json.dumps(cfg))
    subprocess.run([sb, "check", "-c", cfg_path], cwd=folder, check=True, timeout=10)
    # Replace the OS TUN with SOCKS for isolated TCP/UDP echo. Keep live rule downloads.
    socks = free_port()
    cfg["inbounds"] = [dict(type="socks", listen=HOST, listen_port=socks)]
    cfg["route"]["rules"] = []
    # The default physical interface cannot reach loopback peers on macOS.
    cfg["route"]["auto_detect_interface"] = False
    cfg["route"]["final"] = "gateway"
    del cfg["experimental"]
    if protocol == "wireguard":
        # A working rule credential must not also grant a second data channel.
        cfg["route"]["final"] = "rules-only"
        cfg_path.write_text(json.dumps(cfg))
        wireguard_observation("rules-only/before-process")
        with lifecycle_diagnostics("wireguard rules-only client", running(folder, [sb, "run", "-c", cfg_path], socks)):
            for udp in (False, True):
                lifecycle_probe("rules-only", socks, udp, True, "192.0.2.33")
        wireguard_observation("rules-only/after-process")
        cfg["route"]["final"] = "gateway"
    cfg_path.write_text(json.dumps(cfg))
    with lifecycle_diagnostics(f"{protocol} data client", running_profile(folder, [sb, "run", "-c", cfg_path], socks, protocol)):
        for udp in (False, True):
            # Trojan and SS return the actual source address after a host rewrite.
            target = HOST if udp and protocol in ("ss", "trojan") else "192.0.2.33"
            lifecycle_probe("data", socks, udp, False, target)
        time.sleep(1.2)
        row = next(r for r in api(admin)["rows"] if r["id"] == uid)
        assert row["up"] and row["down"] and row["ip"] == HOST, row
        usage_url = f"http://{HOST}:{admin}/_bifrost/api/metrics/usage"
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(usage_url, timeout=5) as r:
            usage = json.load(r)
        account = next(item for item in usage["accounts"] if item["name"] == f"{protocol}/{uid}")
        label = next(item for item in usage["devices"] if item["name"] == device["name"])
        for key in ("flows", "upload_bytes", "download_bytes"):
            assert account[key] == label[key] > 0, (protocol, key)
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(
            f"http://{HOST}:{admin}/_bifrost/api/traffic?account_name={uid}&account_name_match=equals", timeout=5
        ) as response:
            flows = [r for r in json.load(response)["records"] if r.get("vpn")]
        if os.environ.get("BIFROST_TEST_SUPER_PERFORMANCE") == "1":
            assert len(flows) == 2 and {f["proto"] for f in flows} == {"TCP", "UDP"}, (protocol, flows)
            assert all(f["acct"] == uid and f["cip"] == HOST and
                       f["vpn"]["device_name"] == device["name"] and f["up"] == f["down"] == 40
                       for f in flows), (protocol, flows)
            if protocol == "wireguard":
                assert all(f["vpn"]["tunnel_source"].startswith("10.77.") for f in flows)
            assert sum(f["up"] for f in flows) == account["upload_bytes"]
            assert sum(f["down"] for f in flows) == account["download_bytes"]
        else:
            assert not flows, "opaque flow capture must respect performance mode"
        change("rotate", id=uid)
        lifecycle_probe("rotated", socks, False, True, "192.0.2.33")
    change("edit", id=uid, name="tablet", target="direct")
    change("enable", id=uid, enabled=False)
    change("enable", id=uid, enabled=True)
    assert change("export", id=uid, host=HOST)["bpf"] != bundle["bpf"]
    assert all(r["id"] != uid for r in change("delete", id=uid)["rows"])
    print("PASS", protocol, "export, rules, TCP/UDP, accounting and revocation", flush=True)


def test_existing(folder, sb, admin):
    def policy(document=None, revision=0):
        url = f"http://{HOST}:{admin}/_bifrost/api/policy"
        data = None if document is None else json.dumps(dict(
            action="publish", revision=revision, document=document)).encode()
        req = urllib.request.Request(url, data, {"Content-Type": "application/json"})
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=5) as r:
            return json.load(r)

    state = api(admin)
    before = policy()
    users = [r for r in state["rows"] if r["protocol"] != "wireguard"]
    assert len(users) == 4 and all(not r["managed"] for r in users)
    bindings = [dict(protocol=r["protocol"], user=r["id"], target="auto", device="existing") for r in users]
    updated = policy(dict(before["document"], bindings=bindings), before["revision"])
    try:
        for row in users:
            protocol = row["protocol"]
            bundle = api(admin, "export_startup", revision=state["revision"],
                         protocol=protocol, id=row["id"], host=HOST)
            verify_file(bundle)
            cfg = bundle["config"]
            assert len(cfg["route"]["rule_set"]) == 15
            path = folder / "existing.json"
            path.write_text(json.dumps(cfg))
            subprocess.run([sb, "check", "-c", path], cwd=folder, check=True, timeout=10)
            socks = free_port()
            cfg["inbounds"] = [dict(type="socks", listen=HOST, listen_port=socks)]
            cfg["route"].update(rules=[], auto_detect_interface=False, final="gateway")
            del cfg["experimental"]
            path.write_text(json.dumps(cfg))
            with running_profile(folder, [sb, "run", "-c", path], socks, protocol):
                probe(socks, False, False, "IPv4", False, ipv4_target="192.0.2.33")
            print("PASS", protocol, "startup export, authenticated rule retrieval and echo", flush=True)
        assert api(admin)["revision"] == state["revision"]
    finally:
        policy(before["document"], updated["revision"])


def test_mixed_profile(folder, sb, admin):
    """Use real sing-box to validate the combined profile and both paths."""
    def change(action, **args):
        return api(admin, action, revision=api(admin)["revision"], **args)

    proxy_id = next(r["id"] for r in change("create", name="mixed-phone",
        protocol="hysteria2", target="auto")["rows"] if r["managed"] and r["name"] == "mixed-phone")
    wg_id = next(r["id"] for r in change("create", name="mixed-private",
        protocol="wireguard", target="auto")["rows"] if r["managed"] and r["name"] == "mixed-private")
    try:
        bundle = change("export_mixed", id=proxy_id, private_id=wg_id, host=HOST)
        verify_file(bundle)
        cfg = bundle["config"]
        assert cfg["outbounds"][1]["tag"] == "gateway"
        assert cfg["endpoints"][0]["tag"] == "private-network"
        assert cfg["endpoints"][0]["peers"][0]["allowed_ips"] == ["10.77.0.0/24"]
        assert cfg["dns"]["rules"][0]["server"] == "private-dns"
        path = folder / "mixed.json"
        path.write_text(json.dumps(cfg))
        subprocess.run([sb, "check", "-c", path], cwd=folder, check=True, timeout=15)
        socks = free_port()
        cfg["inbounds"] = [dict(type="socks", listen=HOST, listen_port=socks)]
        cfg["route"].update(auto_detect_interface=False, final="gateway")
        # Retain private DNS/resolve and CIDR rules. Remove public policy
        # examples for the loopback public echo fixture.
        cfg["route"]["rules"] = cfg["route"]["rules"][:3]
        del cfg["experimental"]
        path.write_text(json.dumps(cfg))
        with running(folder, [sb, "run", "-c", path], socks):
            for udp in (False, True):
                probe(socks, udp, False, "IPv4", False, ipv4_target="192.0.2.33")
            # Deny-all ACL: private self-address must not be routed through
            # the ordinary public proxy. An authenticated WG session should
            # appear when the internal resolver query is made.
            hostname = f"device-{wg_id}.bifrost.internal"
            result = subprocess.run(["curl", "-q", "--noproxy", "", "--proxy",
                f"socks5h://{HOST}:{socks}", "--max-time", "5", "-fsS",
                f"http://{hostname}:7455/"], capture_output=True, timeout=8)
            assert result.returncode != 0, "deny-all private ACL admitted traffic"
            deadline = time.monotonic() + 5
            while time.monotonic() < deadline:
                row = next(r for r in api(admin)["rows"] if r["id"] == wg_id)
                if row.get("wireguard_status", {}).get("online"):
                    break
                time.sleep(0.1)
            else:
                raise AssertionError("Mixed profile did not establish authenticated private endpoint")
        print("PASS mixed HY2/WireGuard config, internet TCP/UDP and private deny-all", flush=True)
    finally:
        change("delete", id=wg_id)
        change("delete", id=proxy_id)


def run(folder, binary, sb):
    admin = free_port()
    rules = ROOT / "e2e-tests/rules/udp_tunnels/loopback.txt"
    flags = ["--super-performance-mode"] if os.environ.get("BIFROST_TEST_SUPER_PERFORMANCE") == "1" else []
    with lifecycle_diagnostics("policy devices gateway", bifrost(folder, binary, admin, "--rules-file", str(rules), *flags, log_level="debug", **listeners(sb))):
        wait_for_listeners(admin)
        test_existing(folder, sb, admin)
        for protocol in PROTOCOLS:
            test_protocol(folder, sb, admin, protocol)
    mesh = folder / "private"
    mesh.mkdir()
    env = listeners(sb)
    env["BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL"] = '{"rules":[]}'
    with bifrost(mesh, binary, admin, "--rules-file", str(rules), *flags, **env):
        wait_for_listeners(admin)
        test_mixed_profile(mesh, sb, admin)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-devices-", dir=ROOT) as tmp:
        run(Path(tmp), os.environ["BIFROST_BIN"], os.environ["SING_BOX_BIN"])
