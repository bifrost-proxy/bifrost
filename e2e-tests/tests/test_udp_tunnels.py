#!/usr/bin/env python3
"""Opt-in interop test. BIFROST_BIN and SING_BOX_BIN point at real binaries."""
from pathlib import Path
import hashlib
import json
import os
import secrets
import ssl
import subprocess
import tempfile
import uuid

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, probe, running


def pair(sb):
    lines = subprocess.check_output([sb, "generate", "wg-keypair"], text=True)
    return tuple(line.split(": ", 1)[1] for line in lines.splitlines())


def client(folder, sb, protocol, options, reject, reason=""):
    port = free_port()
    key = "endpoints" if protocol == "wireguard" else "outbounds"
    cfg = {
        "inbounds": [{"type": "socks", "listen": HOST, "listen_port": port}],
        key: [dict(type=protocol, tag="test", **options)],
        "route": {"final": "test"},
    }
    config = folder / "client.json"
    config.write_text(json.dumps(cfg))
    with running(folder, [sb, "run", "-c", config], port):
        for udp in (False, True):
            probe(port, udp, reject, "IPv4", False, ipv4_target="192.0.2.33",
                  payload_size=2690 if udp and protocol != "wireguard" else 32)
            mode = options.get("udp_relay_mode", "native") if protocol == "tuic" else ""
            label = f"{protocol}/{mode}" if mode else protocol
            print("PASS", label, "UDP" if udp else "TCP", "reject" if reject else "echo", reason, flush=True)


def run(folder, binary, sb):
    server, peer = pair(sb), pair(sb)
    uid, hy, tu = str(uuid.uuid4()), secrets.token_hex(20), secrets.token_hex(20)
    ports = set()
    while len(ports) < 4:
        ports.add(free_port())
    admin, wg_port, hy_port, tu_port = ports
    env = dict(
        BIFROST_WIREGUARD_LISTEN=f"{HOST}:{wg_port}",
        BIFROST_WIREGUARD_PRIVATE_KEY=server[0],
        BIFROST_WIREGUARD_PEER_PUBLIC_KEY=peer[1],
        BIFROST_WIREGUARD_PEER_IPS="10.31.0.2",
        BIFROST_HYSTERIA2_LISTEN=f"{HOST}:{hy_port}",
        BIFROST_HYSTERIA2_NAME=HOST,
        BIFROST_HYSTERIA2_USERS=json.dumps({"phone": hy}),
        BIFROST_TUIC_LISTEN=f"{HOST}:{tu_port}",
        BIFROST_TUIC_NAME=HOST,
        BIFROST_TUIC_USERS=json.dumps({uid: tu}),
    )
    def cli(*args):
        return subprocess.check_output(
            [binary, "-p", str(admin), *args], cwd=folder, timeout=12,
            env=dict(os.environ, BIFROST_DATA_DIR=str(folder / "data")), text=True,
        ).strip()

    def certificates(*args):
        return cli("account", "certificates", *args)

    with bifrost(folder, binary, admin):
        assert json.loads(certificates("--json")) == []
        print("PASS default listeners disabled", flush=True)

    rules = ROOT / "e2e-tests/rules/udp_tunnels/loopback.txt"
    with bifrost(folder, binary, admin, "--rules-file", str(rules), **env):
        profiles = {}
        for protocol, port, secret in [("hysteria2", hy_port, hy), ("tuic", tu_port, tu)]:
            cert = folder / "data" / protocol / "ca.crt"
            pem = certificates("--protocol", protocol, "--output", "-")
            assert pem == cert.read_text().strip()
            digest = hashlib.sha256(ssl.PEM_cert_to_DER_cert(pem)).hexdigest()
            assert certificates("--protocol", protocol, "--pin-only") == f"ca-sha256={digest}"
            print("PASS", protocol, "CA export and fingerprint", flush=True)
            options = dict(server=HOST, server_port=port, password=secret,
                           tls=dict(enabled=True, server_name=HOST, alpn=["h3"], certificate_path=str(cert)))
            if protocol == "tuic":
                options.update(uuid=uid)
            profiles[protocol] = options
            client(folder, sb, protocol, options, False)
            if protocol == "tuic":
                client(folder, sb, protocol, dict(options, udp_relay_mode="quic"), False)
            client(folder, sb, protocol, dict(options, password=secrets.token_hex(20)), True, "password")
        wg = dict(address=["10.31.0.2/32"], mtu=1280, private_key=peer[0],
                  peers=[dict(address=HOST, port=wg_port, public_key=server[1], allowed_ips=["0.0.0.0/0"])])
        client(folder, sb, "wireguard", wg, False)
        client(folder, sb, "wireguard", dict(wg, private_key=pair(sb)[0]), True, "key")
        client(folder, sb, "wireguard", dict(wg, address=["10.31.0.9/32"]), True, "source")
        profiles["wireguard"] = wg
        policy = folder / "policy.json"
        identities = {"wireguard": "peer", "hysteria2": "phone", "tuic": uid}
        policy.write_text(json.dumps(dict(
            nodes=[], sets=[], groups=[], routes=[],
            bindings=[dict(protocol=k, user=v, target="deny") for k, v in identities.items()],
        )))
        assert json.loads(cli("policy", "publish", policy, "--revision", "0"))["revision"] == 1
        for name, options in profiles.items():
            client(folder, sb, name, options, True, "policy")
        assert json.loads(cli("policy", "rollback", "0", "--revision", "1"))["revision"] == 2
        for name, options in profiles.items():
            client(folder, sb, name, options, False, "rollback")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O so validation is enabled")
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-udp-", dir=ROOT) as tmp:
        run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(), Path(os.environ["SING_BOX_BIN"]).resolve())
