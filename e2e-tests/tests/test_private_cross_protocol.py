#!/usr/bin/env python3
"""Real sing-box encrypted ingress -> private WireGuard peer, loopback only.

Uses a userspace WireGuard endpoint as a real receiver (not a mock and not
an OS tunnel). This fixture proves protocol interoperability; native macOS
and iOS Network Extension/service reachability remain separate tests.
"""
import base64
from contextlib import ExitStack, contextmanager
import json
import hashlib
import os
from pathlib import Path
import secrets
import select
import socket
import subprocess
import tempfile
import time
import uuid
import urllib.error
import urllib.request

from test_policy_devices import api, listeners, verify_file, wait_for_listeners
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


def private_probe(socks, destination, echo, udp=False, reject=False, resolved_ip=B_IP, revoke=None, label=None):
    """Require exact round trip at real target; denied requests must not arrive."""
    port, target_tcp, target_udp = echo
    target = target_udp if udp else target_tcp
    payload = b"private-interop-" + secrets.token_bytes(32)
    address = address_bytes(destination, port)
    token = hashlib.sha256(payload).hexdigest()[:12]
    if label:
        print(f"PROBE {label} destination={destination if destination in (A_IP, B_IP) else 'private-dns'} port={port} token={token} reject={reject}", flush=True)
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
                             bytes(3) + address_bytes(resolved_ip, port) + payload), (
                "UDP reply address, port or payload mismatch"
            )
            if revoke is not None:
                revoke()
                # Reuse the same association and live flow after the server's
                # publication ACK; a new payload must never reach the device.
                try:
                    client.sendto(bytes(3) + address + b"post-revoke", (HOST, int.from_bytes(bound[4:], "big")))
                except OSError:
                    pass  # The proxy may have already closed the association.
                assert not select.select([target], [], [], 2)[0], "revoked live UDP association delivered data"
        else:
            peer, observed = target.accept()
            with peer:
                peer.settimeout(10)
                if label:
                    print(f"ACCEPT {label} listener_port={port} loopback_sender_port={observed[1]} token={token}", flush=True)
                try:
                    actual = read_exact(peer, len(payload))
                except (OSError, ConnectionError) as exc:
                    raise AssertionError(f"TCP pre-payload failure {label or 'proxy-only'} listener_port={port} loopback_sender_port={observed[1]} token={token}: {type(exc).__name__}") from exc
                assert actual == payload, f"TCP request payload mismatch token={token} actual_hash={hashlib.sha256(actual).hexdigest()[:12]}"
                peer.sendall(payload)
                assert read_exact(control, len(payload)) == payload, "TCP reply payload mismatch"
                if revoke is not None:
                    revoke()
                    try:
                        control.sendall(b"post-revoke")
                    except OSError:
                        pass  # A closed client connection is acceptable.
                    ready = select.select([peer], [], [], 2)[0]
                    if ready:
                        try:
                            after = peer.recv(4096)
                        except ConnectionResetError:
                            after = b""
                        assert after == b"", "revoked live TCP connection delivered data"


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


def seed(folder, sb, forward_tcp, forward_udp=None, reverse_tcp=(), reverse_udp=()):
    forward_tcp = [forward_tcp] if isinstance(forward_tcp, int) else list(forward_tcp)
    forward_udp = list(forward_tcp) if forward_udp is None else list(forward_udp)
    reverse_tcp = list(reverse_tcp)
    reverse_udp = list(reverse_udp)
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
    assert len(forward_tcp) + len(forward_udp) <= 128
    assert len(reverse_tcp) + len(reverse_udp) <= 128
    rules = []
    if forward_tcp or forward_udp:
        rules.append({"from": a_id, "to": b_id, "tcp": forward_tcp, "udp": forward_udp})
    if reverse_tcp or reverse_udp:
        rules.append({"from": b_id, "to": a_id, "tcp": reverse_tcp, "udp": reverse_udp})
    env["BIFROST_WIREGUARD_PRIVATE_NETWORK_ACL"] = json.dumps({"rules": rules})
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


def private_policy_api(admin, change=None, conflict=False):
    url = f"http://{HOST}:{admin}/_bifrost/api/policy/private-network"
    data = None if change is None else json.dumps(change).encode()
    req = urllib.request.Request(url, data, {"Content-Type": "application/json"})
    try:
        with urllib.request.build_opener(urllib.request.ProxyHandler({})).open(req, timeout=8) as response:
            assert not conflict, "stale revision unexpectedly applied"
            assert response.headers["Cache-Control"] == "no-store"
            return json.load(response)
    except urllib.error.HTTPError as error:
        if not conflict:
            raise
        assert error.code == 409, f"expected revision conflict, got {error.code}"
        return None


def set_private_enabled(admin, enabled):
    before = private_policy_api(admin)
    assert before["hot_update"] and before["listener_available"] and before["reserved"]
    change = {key: before[key] for key in ("revision", "rules", "groups")}
    change["enabled"] = enabled
    result = private_policy_api(admin, change)
    assert result["revision"] == before["revision"] + 1
    assert result["enabled"] is enabled and result["effective"] is enabled
    assert result["rules"] == before["rules"] and result["groups"] == before["groups"]
    # A writer operating on a stale version cannot undo an acknowledged update.
    private_policy_api(admin, dict(change, enabled=not enabled), conflict=True)
    assert private_policy_api(admin)["revision"] == result["revision"]


class MixedFixtures:
    """A unique real service port per probe, fixed at initial ACL publication.

    No retry, no backlog draining: every used socket remains monitored until
    the test ends. A late connection, even an empty TCP accept, is a strict
    failure identifying its original operation rather than contaminating a
    later positive probe. Static ACLs allow every planned positive port
    through all enabled revisions, so stale denied-flow resurrection is
    observable; the target fixture cannot hide it behind an unloaded port.
    """
    def __init__(self, stack, baseline):
        self.pools = {}
        self.used = {}
        for protocol in PROTOCOLS:
            for direction in ("forward", "reverse"):
                for udp in (False, True):
                    # Four rounds: two positive probes and one denied probe
                    # per transport/direction; plus disabled and old-key tests.
                    # The live revocation is forward TCP and reverse UDP.
                    positive_count = 10 + int(udp == (direction == "reverse"))
                    for allowed, count in ((True, positive_count), (False, 4)):
                        self.pools[protocol, direction, allowed, udp] = [
                            make_echo(stack) for _ in range(count)
                        ]
        self.all = {key: list(value) for key, value in self.pools.items()}
        self.used.update({sock: f"proxy-only shared port={fixture[0]}"
                          for fixture in baseline for sock in fixture[1:]})
        for key, values in self.all.items():
            for fixture in values:
                for sock in fixture[1:]:
                    self.used[sock] = f"not-yet-issued {key} listener={fixture[0]}"

    def ports(self, direction, allowed=None, udp=None):
        return [fixture[0]
                for (_, dest, permitted, datagram), fixtures in self.all.items()
                if dest == direction and (allowed is None or allowed == permitted)
                and (udp is None or udp == datagram)
                for fixture in fixtures]

    def assert_quiet(self):
        if self.used:
            readable = select.select(list(self.used), [], [], 0)[0]
            assert not readable, ("late/unattributed arrival on earlier probe: "
                                  + ", ".join(self.used[sock] for sock in readable))

    def probe(self, protocol, phase, direction, socks, destination, udp=False,
              allowed=True, reject=False, resolved_ip=B_IP, revoke=None):
        self.assert_quiet()
        fixture = self.pools[protocol, direction, allowed, udp].pop(0)
        for sock in fixture[1:]:
            del self.used[sock]
        label = f"{protocol}/{phase}/{direction}/{'UDP' if udp else 'TCP'}/{'dns' if destination not in (A_IP, B_IP) else 'ip'}"
        try:
            private_probe(socks, destination, fixture, udp, reject,
                          resolved_ip, revoke, label)
        finally:
            # Do not accept/read/drain late bytes or sockets. Preserve them as
            # explicit evidence of a previous unexpected flow.
            for sock, kind in zip(fixture[1:], ("TCP", "UDP")):
                self.used[sock] = f"{label} listener={fixture[0]} arrival={kind}"
        self.assert_quiet()


def test_mixed(folder, sb, admin, protocol, identity, canonical, receiver_id,
               remote_socks, fixtures):
    """Real official single profile, both directions; no proxy-only receive claim."""
    def change(action, **args):
        return api(admin, action, revision=api(admin)["revision"], **args)

    path = folder / f"mixed-{protocol}.json"
    socks = free_port()
    destination = f"device-{receiver_id}.bifrost.internal"
    origin = f"device-{canonical}.bifrost.internal"

    def exported():
        bundle = change("export_mixed", id=identity, private_id=canonical, host=HOST)
        verify_file(bundle)
        cfg = bundle["config"]
        endpoint, = cfg["endpoints"]
        assert endpoint["tag"] == "private-network"
        assert endpoint["address"] == [A_IP + "/32"]
        assert endpoint["system"] is False
        assert endpoint["peers"][0]["allowed_ips"] == ["10.77.0.0/24"]
        assert cfg["dns"]["rules"][0]["server"] == "private-dns"
        assert any(d["tag"] == "private-dns" and d["detour"] == "private-network"
                   for d in cfg["dns"]["servers"])
        assert cfg["route"]["rules"][1]["ip_cidr"] == ["10.77.0.0/24"]
        assert cfg["route"]["rules"][1]["outbound"] == "private-network"
        assert any(out["tag"] == "gateway" for out in cfg["outbounds"])
        # Check the actual export before adapting the OS TUN for CI.
        write_config(path, cfg)
        check_config(sb, path)
        cfg["inbounds"] = [dict(type="socks", listen=HOST, listen_port=socks)]
        cfg["route"].update(auto_detect_interface=False, final="gateway")
        # Incoming WG traffic for the endpoint itself is rewritten to loopback by
        # sing-box 1.14.11. Expose only our two isolated echo fixtures, including
        # the denied port so receiver filtering cannot conceal a server ACL bug.
        cfg["route"]["rules"][:0] = [
            {"inbound": ["private-network"], "source_ip_cidr": [B_IP + "/32"],
             "ip_cidr": [HOST + "/32"], "port": fixtures.ports("reverse"),
             "action": "route", "outbound": "DIRECT"},
            {"inbound": ["private-network"], "action": "reject"},
        ]
        # Keep original private DNS/resolution/rule feed. Ensure both synthetic
        # public echo addresses go through the selected encrypted internet gateway.
        cfg["route"]["rules"].insert(5, {
            "ip_cidr": [HOST + "/32", "192.0.2.33/32"],
            "action": "route", "outbound": "gateway",
        })
        del cfg["experimental"]
        write_config(path, cfg)
        check_config(sb, path)
        return [sb, "run", "-c", path]

    def public_checks():
        for udp in (False, True):
            public = HOST if udp and protocol in ("ss", "trojan") else "192.0.2.33"
            probe(socks, udp, False, "IPv4", False, ipv4_target=public)

    def mixed_probe(phase, direction, destination, udp=False, allowed=True, reject=False, revoke=None):
        return fixtures.probe(protocol, phase, direction,
                              socks if direction == "forward" else remote_socks,
                              destination, udp, allowed, reject,
                              B_IP if direction == "forward" else A_IP, revoke)

    def private_checks(phase):
        print(f"STAGE {protocol}/{phase} private_revision={private_policy_api(admin)['revision']}", flush=True)
        for udp in (False, True):
            mixed_probe(phase, "forward", B_IP, udp)
            mixed_probe(phase, "forward", destination, udp)
            online(admin, canonical)
            mixed_probe(phase, "reverse", A_IP, udp)
            mixed_probe(phase, "reverse", origin, udp)
            mixed_probe(phase, "reverse", A_IP, udp, allowed=False, reject=True)
            mixed_probe(phase, "forward", B_IP, udp, allowed=False, reject=True)

    command = exported()
    with diagnosed(f"mixed {protocol} client", running_profile(folder, command, socks, protocol)):
        public_checks()
        private_checks("initial")
        # Actual admin policy publication on live mixed clients, not process
        # restart or credential rotation. Exercise the current TCP tuple and
        # fresh reverse/forward attempts, then re-enable and prove recovery.
        mixed_probe("live TCP revoke", "forward", B_IP, revoke=lambda: set_private_enabled(admin, False))
        for udp in (False, True):
            mixed_probe("disabled", "forward", B_IP, udp, reject=True)
            mixed_probe("disabled", "reverse", A_IP, udp, reject=True)
        public_checks()
        fixtures.assert_quiet()
        set_private_enabled(admin, True)
        private_checks("after TCP re-enable")
        mixed_probe("live UDP revoke", "reverse", A_IP, udp=True,
                    revoke=lambda: set_private_enabled(admin, False))
        public_checks()
        fixtures.assert_quiet()
        set_private_enabled(admin, True)
        private_checks("after UDP re-enable")
        change("rotate", id=canonical)
        # Independent WireGuard credential revocation must fence old mixed
        # private paths in both directions while the still-valid encrypted
        # proxy credential retains its public egress. No new probes retried.
        for udp in (False, True):
            mixed_probe("old key revoked", "forward", B_IP, udp, reject=True)
            mixed_probe("old key revoked", "reverse", A_IP, udp, reject=True)
        public_checks()
    command = exported()
    with diagnosed(f"mixed {protocol} rotated client", running_profile(folder, command, socks, protocol)):
        public_checks()
        private_checks("rotated key")
    fixtures.assert_quiet()
    print("PASS", protocol, "official mixed profile, bidirectional private TCP/UDP, DNS, live policy revoke/re-enable, WG rotation and public egress", flush=True)


def run(folder, binary, sb):
    with ExitStack() as stack:
        allowed, denied = make_echo(stack), make_echo(stack)
        fixtures = MixedFixtures(stack, (allowed, denied))
        env, canonical, receiver_id, identities, receiver = seed(
            folder, sb,
            [allowed[0]] + fixtures.ports("forward", True, False),
            [allowed[0]] + fixtures.ports("forward", True, True),
            fixtures.ports("reverse", True, False),
            fixtures.ports("reverse", True, True))
        admin, socks = free_port(), free_port()
        # Include a host rewrite for the reserved address to make ACL-denial
        # fallback detectable even if normal operating-system routing cannot
        # reach the synthetic 10.77.0.4 network.
        rules = folder / "rules.txt"
        rules.write_text((ROOT / "e2e-tests/rules/udp_tunnels/loopback.txt").read_text()
                         + f"\n{B_IP} host://{HOST}\n{A_IP} host://{HOST}\n")
        gateway = stack.enter_context(ExitStack())
        gateway.enter_context(diagnosed("Bifrost gateway", bifrost(folder, binary, admin, "--rules-file", str(rules), log_level="debug", **env)))
        wait_for_listeners(admin)
        target = {
            "inbounds": [dict(type="socks", listen=HOST, listen_port=socks)],
            "endpoints": [receiver],
            "outbounds": [{"type": "direct", "tag": "echo"}],
            "dns": {
                "servers": [{"type": "udp", "tag": "private-dns", "server": "10.77.0.1",
                             "server_port": 53, "detour": "private-peer"}],
                "rules": [{"domain_suffix": ["bifrost.internal"], "action": "route",
                           "server": "private-dns", "disable_cache": True}],
                "strategy": "ipv4_only",
            },
            "route": {
                # The deliberately denied fixture port is also reachable by
                # the receiver itself, ensuring its filter cannot hide a
                # server ACL failure. No other loopback service is exposed.
                "rules": [
                    # sing-box 1.14.11 WireGuard endpoint's NewConnectionEx
                    # and NewPacketConnectionEx map the endpoint's own IP to
                    # loopback *before* running routing rules. Match the
                    # actual routed address and exact synthetic gateway.
                    {"inbound": ["private-peer"], "source_ip_cidr": ["10.77.0.1/32", A_IP + "/32"],
                     "ip_cidr": [HOST + "/32"], "port": [allowed[0], denied[0]] + fixtures.ports("forward"),
                     "action": "route", "outbound": "echo"},
                    {"inbound": ["private-peer"], "action": "reject"},
                    {"domain_suffix": ["bifrost.internal"], "action": "resolve", "server": "private-dns"},
                    {"ip_cidr": ["10.77.0.0/24"], "action": "route", "outbound": "private-peer"},
                    {"domain_suffix": ["bifrost.internal"], "action": "reject"},
                ],
                "final": "private-peer",
            },
        }
        config = folder / "receiver.json"
        write_config(config, target)
        check_config(sb, config)
        receiver_process = stack.enter_context(ExitStack())
        receiver_process.enter_context(diagnosed("WireGuard receiver", running(folder, [sb, "run", "-c", config], socks)))
        # Establish the real target's authenticated transport with a known
        # public echo before sending any bridge traffic.
        probe(socks, False, False, "IPv4", False, ipv4_target="192.0.2.33")
        online(admin, receiver_id)
        for protocol, identity in identities.items():
            test_proxy(folder, sb, admin, protocol, identity, canonical,
                       f"device-{receiver_id}.bifrost.internal", allowed, denied)
        for protocol, identity in identities.items():
            test_mixed(folder, sb, admin, protocol, identity, canonical, receiver_id,
                       socks, fixtures)
        fixtures.assert_quiet()
        assert not any(fixtures.pools.values()), "all preallocated mixed probes must be exercised"
        # Stop the isolated processes, restart with the original startup ACL
        # still present, and prove it cannot silently re-enable saved policy.
        set_private_enabled(admin, False)
        saved = private_policy_api(admin)
        receiver_process.close()
        gateway.close()
        gateway.enter_context(diagnosed("Bifrost restart", bifrost(folder, binary, admin, "--rules-file", str(rules), log_level="debug", **env)))
        deadline = time.monotonic() + 10
        while True:
            restarted = private_policy_api(admin)
            if restarted["hot_update"] and restarted["listener_available"]:
                break
            assert time.monotonic() < deadline, "private listener not ready after restart"
            time.sleep(0.1)
        assert restarted["revision"] == saved["revision"]
        assert not restarted["enabled"] and not restarted["effective"] and restarted["reserved"]
        assert restarted["rules"] == saved["rules"] and restarted["groups"] == saved["groups"]
        receiver_process.enter_context(diagnosed("WireGuard receiver after restart", running(folder, [sb, "run", "-c", config], socks)))
        probe(socks, False, False, "IPv4", False, ipv4_target="192.0.2.33")
        fixtures.assert_quiet()
        print("PASS private policy disabled state and revision survive gateway restart, startup seed cannot override, public route works", flush=True)


if __name__ == "__main__":
    assert __debug__, "run without -O"
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-private-cross-", dir=ROOT) as tmp:
        run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(),
            Path(os.environ["SING_BOX_BIN"]).resolve())
