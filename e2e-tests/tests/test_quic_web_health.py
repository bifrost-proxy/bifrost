#!/usr/bin/env python3
"""Real h3, official Hysteria 2 and independent TUIC. No external destinations."""
import asyncio
import http.client
import json
import os
import secrets
import ssl
import subprocess
import tempfile
import time
import uuid
from contextlib import AsyncExitStack, contextmanager
from pathlib import Path

from aioquic.asyncio import connect
from aioquic.quic.configuration import QuicConfiguration
from aioquic.quic.events import ConnectionTerminated, ProtocolNegotiated

from test_network_policy import echo
from test_policy_devices import api as devices
from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, probe, running
from test_vpn_inspection import H3, api

HTML = "<!doctype html><title>Local fixture</title><p>Ready</p>"
PATH = "/_bifrost/api/config/vpn/quic/diagnose"
PROTOCOLS = ("hysteria2", "tuic")
STEPS = ("client", "quic_tls", "auth", "tcp", "udp")


class Browser(H3):
    alpn = None

    def quic_event_received(self, event):
        if isinstance(event, ProtocolNegotiated):
            self.alpn = event.alpn_protocol
        if isinstance(event, ConnectionTerminated):
            for future, _, _ in self.pending.values():
                if not future.done():
                    future.set_exception(ConnectionError("closed"))
        super().quic_event_received(event)

    async def request(self, authority, path, method="GET", extra=()):
        stream = self._quic.get_next_available_stream_id()
        future = asyncio.get_running_loop().create_future()
        self.pending[stream] = future, {}, bytearray()
        headers = [(b":method", method.encode()), (b":scheme", b"https"),
                   (b":authority", authority.encode()), (b":path", path.encode())]
        self.http.send_headers(stream, headers + list(extra), end_stream=True)
        self.transmit()
        try:
            return await asyncio.wait_for(future, 3)
        finally:
            self.pending.pop(stream, None)


async def website(folder, port, enabled, secret):
    ca = folder / "data/hysteria2/ca.crt"
    cfg = QuicConfiguration(is_client=True, alpn_protocols=["h3"], server_name=HOST,
                            cafile=str(ca), verify_mode=ssl.CERT_REQUIRED, idle_timeout=5)
    host = f"{HOST}:{port}"
    async with connect(HOST, port, configuration=cfg, create_protocol=Browser) as browser:
        assert browser.alpn == "h3"
        if not enabled:
            try:
                headers, body = await browser.request(host, "/")
                assert headers[b":status"] == b"404" and not body
            except ConnectionError:
                pass  # The legacy listener may close immediately after the 404.
            print("PASS default HY2 has no public page")
            return
        response, head = await asyncio.gather(
            browser.request(host, "/"), browser.request(host, "/index.html", "HEAD"))
        headers, body = response
        assert headers[b":status"] == b"200" and body == HTML.encode()
        assert headers[b"content-type"].startswith(b"text/html")
        assert headers[b"cache-control"] == b"no-store"
        assert headers[b"x-content-type-options"] == b"nosniff"
        assert b"default-src 'none'" in headers[b"content-security-policy"]
        assert headers[b"referrer-policy"] == b"no-referrer"
        assert head[0][b":status"] == b"200" and not head[1]
        assert int(headers[b"content-length"]) == len(body)
        assert head[0][b"content-type"] == headers[b"content-type"]
        print("PASS aioquic verified CA, ALPN", browser.alpn, "GET", headers[b":status"].decode(),
              "bytes", len(body), "HEAD", head[0][b":status"].decode())
        for authority, path, method, extra in [
            (host, "/auth", "GET", []), (host, "/_bifrost/api/config", "GET", []),
            (host, "/%2e%2e/config.toml", "GET", []), (host, "/?token=private", "GET", []),
            ("other.test", "/", "GET", []), (host, "/", "POST", []),
            (host, "/", "GET", [(b"authorization", b"private")]),
            (host, "/", "GET", [(b"cookie", b"secret=private")]),
            (host, "/", "GET", [(b"x-bifrost-csrf", b"private")]),
            (host, "/", "GET", [(b"hysteria-auth", secret.encode())]),
            ("hysteria", "/auth", "POST", [(b"hysteria-auth", secret.encode())]),
        ]:
            headers, body = await browser.request(authority, path, method, extra)
            assert headers[b":status"] == b"404" and not body and b"hysteria-udp" not in headers
        assert (await browser.request(host, "/"))[1] == HTML.encode()
        print("PASS public connection stays web-only, fixed resource and private paths isolated")
    for auth in [[], [b"wrong"], [secret.encode(), b"wrong"], [b"wrong", secret.encode()]]:
        async with connect(HOST, port, configuration=cfg, create_protocol=Browser) as browser:
            headers, body = await browser.request("hysteria", "/auth", "POST",
                                                  [(b"hysteria-auth", value) for value in auth])
            assert headers[b":status"] == b"404" and not body
            assert b"hysteria-udp" not in headers and b"hysteria-cc-rx" not in headers
    print("PASS missing, incorrect and duplicate authentication rejected on fresh connections")
    # Keep the same host address and trust root. Only the expected TLS name changes.
    cfg.server_name = "mismatch.invalid"
    try:
        async with connect(HOST, port, configuration=cfg, create_protocol=Browser):
            raise AssertionError("certificate for a different server name accepted")
    except ConnectionError:
        print("PASS mismatched TLS name rejected")


async def public_capacity(fixture):
    # Keep the public pool full while an ordinary authenticated client exchanges
    # application data. A seventeenth visitor must not consume a relay permit.
    port = fixture.ports["hysteria2"]
    authority = f"{HOST}:{port}"
    cfg = QuicConfiguration(is_client=True, alpn_protocols=["h3"], server_name=HOST,
                            cafile=str(fixture.folder / "data/hysteria2/ca.crt"),
                            verify_mode=ssl.CERT_REQUIRED, idle_timeout=10)
    async with AsyncExitStack() as stack:
        async def visit():
            return await stack.enter_async_context(
                connect(HOST, port, configuration=cfg, create_protocol=Browser))
        visitors = [await visit() for _ in range(16)]
        for browser in visitors:
            assert (await browser.request(authority, "/"))[1] == HTML.encode()
        extra = await visit()
        try:
            await extra.request(authority, "/")
        except ConnectionError:
            pass  # A full pool may close before the first response arrives.
        await asyncio.wait_for(extra.wait_closed(), 2)

        def verify_relay():
            with fixture.client("hysteria2") as local:
                echo(local, HOST, "socks")
                echo(local, HOST, "udp")

        await asyncio.to_thread(verify_relay)
        for browser in visitors:
            assert (await browser.request(authority, "/"))[1] == HTML.encode()
        # The two responses above count towards the 32-request lifetime.
        for _ in range(29):
            assert (await visitors[0].request(authority, "/"))[1] == HTML.encode()
        try:
            await visitors[0].request(authority, "/")
        except ConnectionError:
            pass
        await asyncio.wait_for(visitors[0].wait_closed(), 2)
        print("PASS 16 persistent visitors, bounded request count and authenticated TCP/UDP")


def diagnostic(port, data, status=200, *, csrf=True):
    conn = http.client.HTTPConnection(HOST, port, timeout=12)
    try:
        headers = {"Origin": f"http://{HOST}:{port}", "Content-Type": "application/json"}
        if csrf:
            headers["X-Bifrost-CSRF"] = api(port, "/security/csrf")["csrf_token"]
        conn.request("POST", PATH, json.dumps(data), headers)
        response = conn.getresponse()
        assert response.status == status, (response.status, status)
        return json.loads(response.read())
    finally:
        conn.close()


class Fixture:
    def __init__(self, folder):
        self.folder = folder
        (folder / "data").mkdir()
        (folder / "data/config.toml").write_text(
            "[sync]\nenabled = false\nauto_sync = false\n[system_proxy]\nenabled = false\nauto_enable = false\n")
        ports = set()
        while len(ports) < 3:
            ports.add(free_port())
        self.admin = ports.pop()
        self.ports = {p: ports.pop() for p in PROTOCOLS}
        self.users = {"hysteria2": "fixture", "tuic": str(uuid.uuid4())}
        self.testers = {"hysteria2": "diagnostic", "tuic": str(uuid.uuid4())}
        self.credentials = {
            p: {user: secrets.token_hex(24) for user in (self.users[p], self.testers[p])}
            for p in PROTOCOLS
        }

    def server(self, *args, enabled=True, managed=False):
        options = {"HOME": str(self.folder)}
        for p in PROTOCOLS:
            prefix = f"BIFROST_{p.upper()}_"
            if not managed:
                options[prefix + "LISTEN"] = f"{HOST}:{self.ports[p]}"
            options[prefix + "NAME"] = HOST
            options[prefix + "USERS"] = json.dumps(self.credentials[p])
            if enabled:
                options[prefix + "PROBE_USER"] = self.testers[p]
        if enabled:
            options["BIFROST_HYSTERIA2_WEB_HTML"] = HTML
        return bifrost(self.folder, Path(os.environ["BIFROST_BIN"]).resolve(), self.admin, *args, **options)

    @contextmanager
    def client(self, p, wrong=False, relay_port=None):
        local = free_port()
        port = relay_port or self.ports[p]
        path = self.folder / (p + ("-invalid" if wrong else "") + ".json")
        ca = str(self.folder / "data" / p / "ca.crt")
        secret = secrets.token_hex(24) if wrong else self.credentials[p][self.users[p]]
        if p == "hysteria2":
            profile = dict(server=f"{HOST}:{port}", auth=secret, fastOpen=False,
                           tls=dict(sni=HOST, ca=ca), socks5=dict(listen=f"{HOST}:{local}"))
            command = [Path(os.environ["HYSTERIA_BIN"]).resolve(), "client", "--disable-update-check", "-c", path]
        elif os.environ.get("TUIC_BIN"):
            profile = dict(relay=dict(server=f"{HOST}:{port}", ip=HOST, uuid=self.users[p], password=secret,
                                      certificates=[ca], disable_native_certs=True, alpn=["h3"],
                                      zero_rtt_handshake=False, udp_relay_mode="native"),
                           local=dict(server=f"{HOST}:{local}"))
            command = [Path(os.environ["TUIC_BIN"]).resolve(), "-c", path]
        else:
            profile = dict(inbounds=[dict(type="socks", listen=HOST, listen_port=local)],
                           outbounds=[dict(type="tuic", server=HOST, server_port=port,
                                           uuid=self.users[p], password=secret,
                                           tls=dict(enabled=True, server_name=HOST, alpn=["h3"], certificate_path=ca))])
            command = [Path(os.environ["SING_BOX_BIN"]).resolve(), "run", "-c", path]
        path.write_text(json.dumps(profile))
        if p == "hysteria2" and wrong:
            result = subprocess.run(command, cwd=self.folder, timeout=12, stdout=subprocess.PIPE,
                                    stderr=subprocess.STDOUT, env=dict(os.environ, HOME=str(self.folder)))
            assert result.returncode != 0 and b"auth" in result.stdout.lower()
            assert secret.encode() not in result.stdout
            yield None
            return
        with running(self.folder, command, local, HOME=str(self.folder)):
            yield local

    def ui(self, mode, ready_again):
        if os.environ.get("BIFROST_QUIC_UI") == "1":
            time.sleep(max(0, ready_again - time.monotonic()))
            subprocess.run(["node", ROOT / "web/tests/ui/quic-health.mjs", str(self.admin), mode],
                           check=True, timeout=90)

    def check(self, enabled):
        with self.server(enabled=enabled) as log:
            secret = self.credentials["hysteria2"]["fixture"]
            asyncio.run(website(self.folder, self.ports["hysteria2"], enabled, secret))
            if enabled:
                asyncio.run(public_capacity(self))
            tuning = api(self.admin, "/config/vpn/quic")
            for protocol in PROTOCOLS:
                assert tuning[protocol]["congestion_control"] == "auto" and not tuning[protocol]["segmentation_offload"]
                req = {"protocol": protocol}
                diagnostic(self.admin, req, 403, csrf=False)
                diagnostic(self.admin, {**req, "target": HOST}, 400)
                report = diagnostic(self.admin, req)
                assert report["listening"] and report["scope"] == "loopback"
                assert report["port"] == self.ports[protocol] and report["address"] == HOST
                diagnostic(self.admin, req, 429)
                ready_again = time.monotonic() + 5
                layers = report["layers"]
                for name in STEPS:
                    step = layers[name]
                    if enabled or name in ("client", "quic_tls"):
                        assert step["status"] == "passed" and step["elapsed_ms"] >= 0, (protocol, name, step)
                    else:
                        assert step["status"] == "unknown" and layers["reason"] == "no_test_account"
                assert all(key not in json.dumps(report) for key in self.credentials[protocol].values())
                print("PASS", protocol, "diagnostics", layers)
                with self.client(protocol) as local:
                    echo(local, HOST, "socks")
                    echo(local, HOST, "udp")
                print("PASS", protocol, "independent TCP/UDP through authenticated listener")
                if enabled:
                    with self.client(protocol, wrong=True) as local:
                        if protocol == "tuic":
                            for udp in (False, True):
                                probe(local, udp, True, "IPv4", False)
                        else:
                            assert local is None
                    print("PASS", protocol, "independent client rejected with incorrect credentials")
            assert api(self.admin, "/config/vpn/quic") == tuning
            self.ui("enabled" if enabled else "missing", ready_again)
            log.seek(0)
            output = log.read()
            for entries in self.credentials.values():
                assert all(key.encode() not in output for key in entries.values())

    def rebind(self):
        # A moved --vpn listener must advertise the new socket and discard
        # both the old registration and its cooldown, even within five seconds.
        used = {self.admin, *self.ports.values()}

        def new_port():
            while (port := free_port()) in used:
                pass
            used.add(port)
            return port

        ports = {p + "_port": port for p, port in self.ports.items()}
        for name in ("https", "ss", "trojan", "wireguard"):
            ports[name + "_port"] = new_port()
        args = ["--vpn", "--vpn-bind", HOST, "--vpn-name", HOST]
        for name, port in ports.items():
            args += ["--https" if name == "https_port" else "--" + name.replace("_", "-"), str(port)]
        with self.server(*args, managed=True):
            assert api(self.admin, "/config/vpn")["ports"] == ports
            for p in PROTOCOLS:
                assert diagnostic(self.admin, {"protocol": p})["port"] == self.ports[p]
            moved = dict(ports, hysteria2_port=new_port(), tuic_port=new_port())
            edit = dict(expected=ports, ports=moved)
            assert api(self.admin, "/config/vpn", edit)["ports"] == moved
            api(self.admin, "/config/vpn", edit, 409)
            live = {s["protocol"]: s["port"] for s in api(self.admin, "/config/vpn/listeners")}
            for p in PROTOCOLS:
                self.ports[p] = moved[p + "_port"]
                report = diagnostic(self.admin, {"protocol": p})
                assert report["port"] == live[p] == self.ports[p]
                assert all(report["layers"][step]["status"] == "passed" for step in STEPS)
                with self.client(p) as local:
                    echo(local, HOST, "socks")
                    echo(local, HOST, "udp")
            asyncio.run(website(self.folder, self.ports["hysteria2"], True, self.credentials["hysteria2"]["fixture"]))
            print("PASS managed port change, stale write rejected, checks and clients use new listeners")

    def managed_accounts(self):
        # Keep unrelated working startup users installed. A disabled device must
        # never cause a probe to pick a different account.
        def change(action, **args):
            return devices(self.admin, action, revision=devices(self.admin)["revision"], **args)

        with self.server(enabled=False):
            for protocol in PROTOCOLS:
                rows = change("create", name="check " + protocol, protocol=protocol, target="auto")["rows"]
                self.testers[protocol] = next(row["id"] for row in rows
                                              if row["managed"] and row["protocol"] == protocol)
        with self.server():
            for protocol in PROTOCOLS:
                layers = diagnostic(self.admin, {"protocol": protocol})["layers"]
                assert all(layers[step]["status"] == "passed" for step in STEPS), layers
                change("enable", id=self.testers[protocol], enabled=False)
            time.sleep(5)
            for protocol in PROTOCOLS:
                layers = diagnostic(self.admin, {"protocol": protocol})["layers"]
                assert layers["reason"] == "no_test_account"
                assert all(layers[step]["status"] == "passed" for step in STEPS[:2]), layers
                assert all(layers[step] == {"status": "unknown"} for step in STEPS[2:]), layers
            print("PASS disabled test devices leave authentication, TCP and UDP unknown")

    def blocked(self):
        rules = ROOT / "e2e-tests/rules/udp_tunnels/quic_diagnostics_denied.txt"
        with self.server("--rules-file", str(rules)):
            before = api(self.admin, "/config/vpn/quic")
            for protocol in PROTOCOLS:
                layers = diagnostic(self.admin, {"protocol": protocol})["layers"]
                assert all(layers[step]["status"] == "passed" for step in STEPS[:3]), layers
                assert layers["tcp"] == {"status": "failed"}, layers
                assert layers["udp"] == {"status": "timeout"}, layers
                print("PASS", protocol, "authenticated, TCP refused, UDP timed out, no direct fallback")
            self.ui("blocked", time.monotonic() + 5)
            assert before == api(self.admin, "/config/vpn/quic")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O")
    os.umask(0o077)
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-quic-web-", dir=ROOT) as tmp:
        fixture = Fixture(Path(tmp))
        for configured in (False, True):
            fixture.check(configured)
        fixture.rebind()
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-quic-accounts-", dir=ROOT) as tmp:
        Fixture(Path(tmp)).managed_accounts()
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-quic-denied-", dir=ROOT) as tmp:
        Fixture(Path(tmp)).blocked()
