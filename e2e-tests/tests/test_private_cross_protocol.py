#!/usr/bin/env python3
"""Real sing-box encrypted ingress -> private WireGuard peer, loopback only.

Uses a userspace WireGuard endpoint as a real receiver (not a mock and not
an OS tunnel). This fixture proves protocol interoperability; native macOS
and iOS Network Extension/service reachability remain separate tests.
"""
import base64
from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path
import secrets
import select
import socket
import subprocess
import tempfile
import time
import uuid

from test_policy_devices import api, listeners, verify_file
from test_sing_box_encrypted import (
    ROOT, HOST, bifrost, free_port, probe, read_exact, running, running_profile,
)
from test_udp_tunnels import pair

PROTOCOLS = ("hysteria2", "tuic", "trojan", "ss")
A_IP, B_IP = "10.77.0.3", "10.77.0.4"


def uuid4():
    return str(uuid.uuid4())


def make_echo(stack):
    """Hold a TCP and UDP socket on the same port for all traffic assertions."""
    tcp = stack.enter_context(socket.socket())
    tcp.bind((HOST, free_port()))
    tcp.listen()
    udp = stack.enter_context(socket.socket(type=socket.SOCK_DGRAM))
    udp.bind((HOST, tcp.getsockname()[1]))
    tcp.settimeout(10)
    udp.settimeout(10)
    return tcp.getsockname()[1], tcp, udp


def address_bytes(host, port):
    try:
        address = b"\x01" + socket.inet_aton(host)
    except OSError:
        name = host.encode("ascii")
        address = b"\x03" + bytes([len(name)]) + name
    return address + port.to_bytes(2, "big")


def private_probe(socks, destination, echo, udp=False, reject=False):
    """Require exact round trip at real target; denied requests must not arrive."""
    port, target_tcp, target_udp = echo
    target = target_udp if udp else target_tcp
    payload = b"private-interop-" + secrets.token_bytes(32)
    address = address_bytes(destination, port)
    with (
        socket.create_connection((HOST, socks), timeout=10) as control,
        socket.socket(type=socket.SOCK_DGRAM) as client,
    ):
        client.settimeout(10)
        control.sendall(b"\x05\x01\x00")
        assert read_exact(control, 2) == b"\x05\x00", "SOCKS negotiation"
        try:
            control.sendall(b"\x05\x03\x00\x01" + bytes(6) if udp
                            else b"\x05\x01\x00" + address)
            reply = read_exact(control, 4)
            if reply[:2] != b"\x05\x00":
                raise ConnectionError(f"SOCKS error {reply[1]}")
            assert reply[2:] == b"\x00\x01", "expected IPv4 SOCKS bind"
            bound = read_exact(control, 6)
            if udp:
                client.sendto(bytes(3) + address + payload,
                              (HOST, int.from_bytes(bound[4:], "big")))
            else:
                control.sendall(payload)
        except (ConnectionError, OSError):
            if not reject:
                raise
        ready = select.select([target], [], [], 2 if reject else 10)[0]
        if reject:
            assert not ready, f"denied private {'UDP' if udp else 'TCP'} reached target"
            return
        assert ready, f"private {'UDP' if udp else 'TCP'} did not reach target"
        if udp:
            data, peer = target.recvfrom(4096)
            assert data == payload, "UDP request payload mismatch"
            target.sendto(data, peer)
            # SOCKS can return the original DNS name or its resolved address.
            reply = client.recv(4096)
            assert reply in (bytes(3) + address + payload,
                             bytes(3) + address_bytes(B_IP, port) + payload), (
                "UDP reply address, port or payload mismatch"
            )
        else:
            peer, _ = target.accept()
            with peer:
                peer.settimeout(10)
                assert read_exact(peer, len(payload)) == payload, "TCP request payload mismatch"
                peer.sendall(payload)
                assert read_exact(control, len(payload)) == payload, "TCP reply payload mismatch"


@contextmanager
def diagnosed(label, process):
    """Print a bounded, sanitized tail on failure, not credentials/configs."""
    with process as log:
        try:
            yield log
        except BaseException:
            size = os.fstat(log.fileno()).st_size
            data = os.pread(log.fileno(), min(size, 16384), max(0, size - 16384))
            # Do not emit arbitrary log contents, URLs, account identifiers,
            # or secrets. Preserve only connection/routing clues from known
            # loopback/private fixture addresses and fixed message types.
            print(f"FAIL diagnostic: {label}", flush=True)
            patterns = (
                "inbound connection", "outbound connection", "packet connection",
                "inbound DNS packet", "QUIC client authenticated", "QUIC relay closed",
                "private encrypted relay finished", "PermissionDenied", "permission denied",
                "Connection reset", "connection reset", "deadline", "timed out",
                "reject", "failed", "error",
            )
            for line in data.decode(errors="replace").splitlines()[-100:]:
                matched = next((pattern for pattern in patterns if pattern.lower() in line.lower()), None)
                if matched:
                    endpoint = next((ip for ip in (B_IP, "10.77.0.1", HOST, "192.0.2.33") if ip in line), "")
                    print(f"  {matched} {endpoint}".rstrip(), flush=True)
            raise


def write_config(path, config):
    # Profiles include credentials; never print them or include in test logs.
    path.write_text(json.dumps(config))
    path.chmod(0o600)


def check_config(sb, path):
    result = subprocess.run([sb, "check", "-c", path], cwd=path.parent,
                            timeout=15, capture_output=True)
    assert result.returncode == 0, "official sing-box rejected generated configuration"


def online(admin, device):
    deadline = time.monotonic() + 10
    while time.monotonic() < deadline:
        row = next(r for r in api(admin)["rows"] if r["id"] == device)
        if (row.get("wireguard_status") or {}).get("online"):
            return
        time.sleep(0.1)
    raise AssertionError("real WireGuard target never became authenticated/online")


def source_record(protocol, name, key, address=None):
    return dict(protocol=protocol, name=name, target="auto", enabled=True,
                secret=key, address=address,
                feed_secret=secrets.token_hex(32) if address else None)


def seed(folder, sb, allowed_port):
    env = listeners(sb)
    server, bootstrap, a, b = pair(sb), pair(sb), pair(sb), pair(sb)
    env.update(BIFROST_WIREGUARD_PRIVATE_KEY=server[0],
               BIFROST_WIREGUARD_PEER_PUBLIC_KEY=bootstrap[1])
    a_id, b_id = uuid4(), uuid4()
    ids = {protocol: uuid4() for protocol in PROTOCOLS}
    rows = {
        a_id: source_record("wireguard", "origin", a[0], A_IP),
        b_id: source_record("wireguard", "receiver", b[0], B_IP),
    }
    for protocol, identity in ids.items():
        key = (base64.b64encode(secrets.token_bytes(16)).decode()
               if protocol == "ss" else secrets.token_hex(32))
        rows[identity] = source_record(protocol, f"bound-{protocol}", key)
    data = folder / "data"
    data.mkdir(mode=0o700)
    store = data / "devices.json"
    write_config(store, dict(revision=1, rows=rows,
                            private_bindings={identity: a_id for identity in ids.values()},
                            private_namespace_reserved=True))
    env["BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL"] = json.dumps({
        "rules": [{"from": a_id, "to": b_id, "tcp": [allowed_port], "udp": [allowed_port]}],
    })
    receiver = {
        "type": "wireguard", "tag": "private-peer", "system": False,
        "address": [B_IP + "/32"], "private_key": b[0], "mtu": 1280,
        "peers": [{"address": HOST, "port": int(env["BIFROST_WIREGUARD_LISTEN"].rsplit(":", 1)[1]),
                   "public_key": server[1], "allowed_ips": ["0.0.0.0/0"],
                   "persistent_keepalive_interval": 5}],
    }
    return env, a_id, b_id, ids, receiver


def test_proxy(folder, sb, admin, protocol, identity, canonical, destination, allowed, denied):
    def change(action, **args):
        return api(admin, action, revision=api(admin)["revision"], **args)

    def profile():
        bundle = change("export", id=identity, host=HOST)
        verify_file(bundle)
        cfg = bundle["config"]
        assert not cfg.get("endpoints"), "proxy-only export included WireGuard credentials"
        assert cfg["dns"]["rules"][0]["server"] == "private-dns"
        assert any(r.get("ip_cidr") == ["10.77.0.0/24"] and
                   r.get("outbound") == "gateway" for r in cfg["route"]["rules"])
        assert any(d["tag"] == "private-dns" and d["detour"] == "gateway"
                   for d in cfg["dns"]["servers"])
        return cfg

    cfg = profile()
    cfg_path = folder / f"{protocol}.json"
    write_config(cfg_path, cfg)
    check_config(sb, cfg_path)

    socks = free_port()
    cfg["inbounds"] = [dict(type="socks", listen=HOST, listen_port=socks)]
    cfg["route"].update(auto_detect_interface=False, final="gateway")
    # Preserve generated DNS/resolve/private routes and remote rule downloads.
    # Force unmatched public fixture requests to the actual authenticated gateway.
    # The public echo fixture is on loopback; overriding only its two IPs
    # ensures even SS/Trojan UDP is sent through the authenticated server,
    # not accidentally answered through the generated ip_is_private DIRECT rule.
    cfg["route"]["rules"].insert(3, {
        "ip_cidr": [HOST + "/32", "192.0.2.33/32"],
        "action": "route", "outbound": "gateway",
    })
    del cfg["experimental"]
    write_config(cfg_path, cfg)
    check_config(sb, cfg_path)
    command = [sb, "run", "-c", cfg_path]
    with diagnosed(f"{protocol} client", running_profile(folder, command, socks, protocol)):
        for udp in (False, True):
            private_probe(socks, B_IP, allowed, udp)
            private_probe(socks, destination, allowed, udp)
            private_probe(socks, B_IP, denied, udp, reject=True)
            public_target = HOST if udp and protocol in ("ss", "trojan") else "192.0.2.33"
            probe(socks, udp, False, "IPv4", False, ipv4_target=public_target)
        change("unbind_private", id=identity)

    # Run the already-exported private-routing profile again. This credential
    # still authenticates for ordinary internet traffic, but must not reach
    # either private destination after its canonical-device binding is removed.
    with diagnosed(f"{protocol} client", running_profile(folder, command, socks, protocol)):
        for udp in (False, True):
            private_probe(socks, B_IP, allowed, udp, reject=True)
            public_target = HOST if udp and protocol in ("ss", "trojan") else "192.0.2.33"
            probe(socks, udp, False, "IPv4", False, ipv4_target=public_target)

    change("bind_private", id=identity, private_id=canonical)
    with diagnosed(f"{protocol} client", running_profile(folder, command, socks, protocol)):
        private_probe(socks, B_IP, allowed)
        change("rotate", id=identity)
        for udp in (False, True):
            private_probe(socks, B_IP, allowed, udp, reject=True)
            probe(socks, udp, True, "IPv4", False, ipv4_target="192.0.2.33")

    # The newly exported rotated credential must retain its explicit binding.
    fresh = profile()
    cfg["outbounds"] = fresh["outbounds"]
    write_config(cfg_path, cfg)
    check_config(sb, cfg_path)
    with diagnosed(f"{protocol} client", running_profile(folder, command, socks, protocol)):
        for udp in (False, True):
            private_probe(socks, B_IP, allowed, udp)
    print("PASS", protocol, "official client, private IP/DNS TCP/UDP, ACL, unbind, rotate, public relay", flush=True)


def run(folder, binary, sb):
    with ExitStack() as stack:
        allowed, denied = make_echo(stack), make_echo(stack)
        env, canonical, receiver_id, identities, receiver = seed(folder, sb, allowed[0])
        admin, socks = free_port(), free_port()
        # Include a host rewrite for the reserved address to make ACL-denial
        # fallback detectable even if normal operating-system routing cannot
        # reach the synthetic 10.77.0.4 network.
        rules = folder / "rules.txt"
        rules.write_text((ROOT / "e2e-tests/rules/udp_tunnels/loopback.txt").read_text()
                         + f"\n{B_IP} host://{HOST}\n")
        stack.enter_context(diagnosed("Bifrost gateway", bifrost(folder, binary, admin, "--rules-file", str(rules), log_level="debug", **env)))
        assert len(api(admin)["listeners"]) == 5
        target = {
            "inbounds": [dict(type="socks", listen=HOST, listen_port=socks)],
            "endpoints": [receiver],
            "outbounds": [{"type": "direct", "tag": "echo"}],
            "route": {
                # The deliberately denied fixture port is also reachable by
                # the receiver itself, ensuring its filter cannot hide a
                # server ACL failure. No other loopback service is exposed.
                "rules": [
                    # sing-box 1.14.11 WireGuard endpoint's NewConnectionEx
                    # and NewPacketConnectionEx map the endpoint's own IP to
                    # loopback *before* running routing rules. Match the
                    # actual routed address and exact synthetic gateway.
                    {"inbound": ["private-peer"], "source_ip_cidr": ["10.77.0.1/32"],
                     "ip_cidr": [HOST + "/32"], "port": [allowed[0], denied[0]],
                     "action": "route", "outbound": "echo"},
                    {"inbound": ["private-peer"], "action": "reject"},
                ],
                "final": "private-peer",
            },
        }
        config = folder / "receiver.json"
        write_config(config, target)
        check_config(sb, config)
        stack.enter_context(diagnosed("WireGuard receiver", running(folder, [sb, "run", "-c", config], socks)))
        # Establish the real target's authenticated transport with a known
        # public echo before sending any bridge traffic.
        probe(socks, False, False, "IPv4", False, ipv4_target="192.0.2.33")
        online(admin, receiver_id)
        for protocol, identity in identities.items():
            test_proxy(folder, sb, admin, protocol, identity, canonical,
                       f"device-{receiver_id}.bifrost.internal", allowed, denied)


if __name__ == "__main__":
    assert __debug__, "run without -O"
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-private-cross-", dir=ROOT) as tmp:
        run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(),
            Path(os.environ["SING_BOX_BIN"]).resolve())
