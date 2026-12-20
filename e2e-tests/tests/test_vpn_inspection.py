#!/usr/bin/env python3
"""Local-only sing-box interop. Requires aioquic, h2 and the two binaries in the environment."""
import asyncio
import base64
import contextlib
import http.client
import http.server
import json
import os
import select
import socket
import ssl
import tempfile
import threading
import time
from pathlib import Path

from aioquic.asyncio import connect, QuicConnectionProtocol
from aioquic.h3.connection import H3Connection, H3_ALPN
from aioquic.h3.events import DataReceived, HeadersReceived
from aioquic.quic.configuration import QuicConfiguration
from h2.connection import H2Connection
from h2.events import DataReceived as H2Data, ResponseReceived, StreamEnded, StreamReset
from test_sing_box_encrypted import HOST, ROOT, free_port, read_exact, running

NAME = "vpn.test"
DEST = b"\x01" + socket.inet_aton("192.0.2.33")
PROTOCOLS = ["https", "ss", "trojan", "hysteria2", "tuic", "wireguard"]
PAYLOAD = b"vpn-inspection"
BULK = bytes(range(256)) * 1024


class Echo(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = BULK if self.path == "/bulk" else b"passthrough"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        payload = self.rfile.read(int(self.headers.get("Content-Length", 0)))
        self.send_response(200 if self.headers.get("X-Test-In") == "yes" and payload == b"vpn-server" else 400)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args):
        pass


def api(port, path, data=None, code=200):
    headers = {}
    if data is not None:
        headers["X-Bifrost-CSRF"] = api(port, "/security/csrf")["csrf_token"]
        headers["Content-Type"] = "application/json"
    c = http.client.HTTPConnection(HOST, port, timeout=8)
    try:
        c.request("GET" if data is None else "PUT", "/_bifrost/api"+path,
                  None if data is None else json.dumps(data), headers)
        r = c.getresponse()
        assert r.status == code, (path, r.status, r.reason)
        return json.loads(r.read())
    finally:
        c.close()


def settings(p, ports, data):
    keys = json.loads((data/"vpn/credentials.json").read_text())
    port = ports[p+"_port"]
    opts = dict(server=HOST, server_port=port)
    if p == "wireguard":
        return dict(address=["10.31.0.2/32"], mtu=1280, private_key=keys["client_private_key"],
                    peers=[dict(address=HOST, port=port, public_key=keys["wireguard_public_key"],
                                allowed_ips=["0.0.0.0/0"])])
    if p == "https":
        return dict(**opts, username="vpn", password=keys["https_password"],
                    tls=dict(enabled=True, server_name=HOST, certificate_path=str(data/"https-proxy/ca.crt")))
    if p == "ss":
        method = "2022-blake3-aes-256-gcm" if ":" in keys["ss_password"] else "aes-256-gcm"
        return dict(**opts, password=keys["ss_password"], method=method)
    opts["tls"] = dict(enabled=True, server_name=HOST, certificate_path=str(data/p/"ca.crt"))
    if p == "tuic":
        opts["uuid"], opts["password"] = next(iter(keys["tuic_users"].items()))
    else:
        opts["password"] = keys[p+"_password"]
    if p != "trojan":
        opts["tls"]["alpn"] = ["h3"]
    return opts


@contextlib.contextmanager
def client(folder, sb, p, ports):
    port = free_port()
    key = "endpoints" if p == "wireguard" else "outbounds"
    cfg = {
        "inbounds": [{"type": "socks", "listen": HOST, "listen_port": port}],
        key: [dict(type={"ss": "shadowsocks", "https": "http"}.get(p, p), tag="test",
                   **settings(p, ports, folder/"data"))],
        "route": {"final": "test"},
    }
    if p == "https":
        # CONNECT must be established before the client can send an HTTP Host
        # header. Dial the loopback benchmark origin instead of the test-net IP.
        cfg["route"]["rules"] = [dict(action="route", outbound="test", override_address=HOST)]
    config = folder / "client.json"
    config.write_text(json.dumps(cfg))
    with running(folder, [sb, "run", "-c", config], port):
        yield port


@contextlib.contextmanager
def socks(port, udp=False, target=443):
    with socket.create_connection((HOST, port), timeout=8) as s:
        s.sendall(b"\x05\x01\x00")
        assert read_exact(s, 2) == b"\x05\x00"
        s.sendall(b"\x05\x03\x00\x01" + bytes(6) if udp else
                  b"\x05\x01\x00" + DEST + target.to_bytes(2, "big"))
        assert read_exact(s, 4) == b"\x05\x00\x00\x01"
        yield s, int.from_bytes(read_exact(s, 6)[4:], "big")


def request(port, ca, path):
    with contextlib.ExitStack() as stack:
        s, _ = stack.enter_context(socks(port, target=443 if ca else 80))
        if ca:
            ctx = ssl.create_default_context(cafile=str(ca))
            ctx.set_alpn_protocols(["http/1.1"])
            s = stack.enter_context(ctx.wrap_socket(s, server_hostname=NAME))
        s.sendall((f"POST /{path} HTTP/1.1\r\nHost: {NAME}\r\nConnection: close\r\nContent-Type: text/plain\r\n"
                   f"Content-Length: {len(PAYLOAD)}\r\n\r\n").encode()+PAYLOAD)
        r = http.client.HTTPResponse(s)
        r.begin()
        if path == "echo":
            assert (r.status, r.getheader("X-Test-Out"), r.read()) == (200, "yes", b"vpn-client"), r.status
        else:
            assert r.status == 451, r.status


def relay(port, origin, expected):
    with socks(port, target=origin) as (s, _):
        s.sendall((f"GET /blocked HTTP/1.1\r\nHost: relay.test:{origin}\r\nConnection: close\r\n\r\n").encode())
        response = http.client.HTTPResponse(s)
        response.begin()
        assert response.status == expected, (response.status, expected)
        if expected == 200:
            assert response.read() == b"passthrough"


def http2(port, ca):
    ctx = ssl.create_default_context(cafile=str(ca))
    ctx.set_alpn_protocols(["h2"])
    with socks(port) as (tcp, _), ctx.wrap_socket(tcp, server_hostname=NAME) as stream:
        assert stream.selected_alpn_protocol() == "h2"
        connection = H2Connection()
        connection.initiate_connection()
        pending = {1, 3}
        headers, bodies = {}, {sid: bytearray() for sid in pending}
        for sid, path in [(1, "/blocked"), (3, "/echo")]:
            connection.send_headers(sid, [
                (":method", "POST"), (":scheme", "https"), (":authority", NAME),
                (":path", path), ("content-type", "text/plain"),
                ("content-length", str(len(PAYLOAD))),
            ])
            connection.send_data(sid, PAYLOAD, end_stream=True)
        stream.sendall(connection.data_to_send())
        while pending:
            data = stream.recv(65536)
            assert data, pending
            for event in connection.receive_data(data):
                if isinstance(event, ResponseReceived):
                    headers[event.stream_id] = dict(event.headers)
                elif isinstance(event, H2Data):
                    bodies[event.stream_id].extend(event.data)
                    connection.acknowledge_received_data(event.flow_controlled_length, event.stream_id)
                elif isinstance(event, StreamEnded):
                    pending.remove(event.stream_id)
                elif isinstance(event, StreamReset):
                    raise AssertionError(event)
            stream.sendall(connection.data_to_send())
        assert headers[1][b":status"] == b"451"
        assert headers[3][b":status"] == b"200" and headers[3][b"x-test-out"] == b"yes"
        assert bodies[3] == b"vpn-client"


class H3(QuicConnectionProtocol):
    def __init__(self, *args, **kwargs):
        super().__init__(*args, **kwargs)
        self.http = H3Connection(self._quic)
        self.pending = {}

    def quic_event_received(self, event):
        for evt in self.http.handle_event(event):
            if isinstance(evt, (DataReceived, HeadersReceived)):
                future, headers, body = self.pending[evt.stream_id]
                if isinstance(evt, HeadersReceived):
                    headers.update(evt.headers)
                else:
                    body.extend(evt.data)
                if evt.stream_ended:
                    future.set_result((headers, body))

    async def post(self, path):
        sid = self._quic.get_next_available_stream_id()
        future = asyncio.get_running_loop().create_future()
        self.pending[sid] = future, {}, bytearray()
        self.http.send_headers(sid, [(b":method", b"POST"), (b":scheme", b"https"),
                                     (b":authority", NAME.encode()), (b":path", path),
                                     (b"content-type", b"text/plain"), (b"content-length", str(len(PAYLOAD)).encode())])
        self.http.send_data(sid, PAYLOAD, end_stream=True)
        self.transmit()
        try:
            return await future
        finally:
            self.pending.pop(sid, None)

    async def bulk(self):
        sid = self._quic.get_next_available_stream_id()
        future = asyncio.get_running_loop().create_future()
        self.pending[sid] = future, {}, bytearray()
        self.http.send_headers(sid, [(b":method", b"GET"), (b":scheme", b"https"),
                                    (b":authority", NAME.encode()), (b":path", b"/bulk")],
                               end_stream=True)
        self.transmit()
        try:
            headers, body = await future
            assert headers[b":status"] == b"200" and body == BULK, (headers.get(b":status"), len(body))
        finally:
            self.pending.pop(sid, None)


async def h3(port, ca):
    config = QuicConfiguration(is_client=True, alpn_protocols=H3_ALPN, server_name=NAME,
                               cafile=str(ca), idle_timeout=6)
    async with connect(HOST, port, configuration=config, create_protocol=H3) as session:
        blocked, echo = await asyncio.gather(session.post(b"/blocked"), session.post(b"/echo"))
        assert blocked[0][b":status"] == b"451", blocked[0].get(b":status")
        assert echo[0][b":status"] == b"200", echo[0].get(b":status")
        assert echo[0].get(b"x-test-out") == b"yes" and echo[1] == b"vpn-client"
        await asyncio.gather(session.bulk(), session.bulk())


def quic(port, ca):
    # Native QUIC goes through SOCKS UDP ASSOCIATE. No HTTP fallback client.
    with socks(port, udp=True) as (_, relay), socket.socket(type=socket.SOCK_DGRAM) as sock:
        sock.bind((HOST, 0))
        stop = threading.Event()

        def forward():
            client_addr = None
            while not stop.is_set():
                if not select.select([sock], [], [], .05)[0]:
                    continue
                data, addr = sock.recvfrom(65535)
                if addr == (HOST, relay):
                    assert data[:4] == b"\0\0\0\1", data[:4]
                    sock.sendto(data[10:], client_addr)
                else:
                    client_addr = addr
                    sock.sendto(bytes(3)+DEST+b"\x01\xbb"+data, (HOST, relay))

        worker = threading.Thread(target=forward, daemon=True)
        worker.start()
        try:
            asyncio.run(asyncio.wait_for(h3(sock.getsockname()[1], ca), 12))
        finally:
            stop.set()
            worker.join()


def check_https_proxy(data, port):
    keys = json.loads((data/"vpn/credentials.json").read_text())
    auth = base64.b64encode(("vpn:" + keys["https_password"]).encode()).decode()
    ctx = ssl.create_default_context(cafile=str(data/"https-proxy/ca.crt"))
    ctx.set_alpn_protocols(["http/1.1"])
    for headers, expected in [({}, 407), ({"Proxy-Authorization": "Basic " + auth}, 451)]:
        connection = http.client.HTTPSConnection(HOST, port, context=ctx, timeout=6)
        try:
            connection.request("GET", "http://vpn.test/blocked", headers=headers)
            response = connection.getresponse()
            assert response.status == expected, (response.status, expected)
            response.read()
        finally:
            connection.close()


def check_standalone(folder, binary, rules):
    data = folder / "standalone"
    admin, secure = free_port(), free_port()
    env = dict(BIFROST_DATA_DIR=str(data), BIFROST_DISABLE_TRAY="1",
               BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1")
    args = [binary, "start", "--port", str(admin), "--rules-file", rules, "--no-system-proxy"]
    managed = args + ["--vpn-bind", HOST, "--vpn-name", HOST, "--https"]
    with running(folder, args + ['--skip-cert-check'], admin, **env):
        assert api(admin, "/config/vpn")["mode"] is None
        assert not (data/"vpn/credentials.json").exists()
    with running(folder, managed + [str(secure)], admin, **env):
        current = api(admin, "/config/vpn")
        assert current["mode"] == "https" and current["ports"]["https_port"] == secure
        check_https_proxy(data, secure)
        changed = dict(current["ports"], https_port=free_port())
        api(admin, "/config/vpn", dict(expected=current["ports"], ports=changed))
        check_https_proxy(data, changed["https_port"])
        with socket.socket() as check:
            check.settimeout(1)
            assert check.connect_ex((HOST, secure)) != 0
    with running(folder, managed, admin, **env):
        assert api(admin, "/config/vpn") == dict(mode="https", ports=changed)
        check_https_proxy(data, changed["https_port"])
    print("PASS ordinary start, HTTPS authentication, hot rebind, bare --https restart", flush=True)


def run(folder, binary, sb):
    admin = free_port()
    def check_listeners(expected):
        for _ in range(50):
            live = api(admin, "/config/vpn/listeners")
            observed = {item["protocol"] + "_port": item["port"] for item in live}
            if observed == expected:
                assert len(live) == len(expected)
                assert all(item["address"] == HOST for item in live)
                return
            time.sleep(0.05)
        raise AssertionError((expected, observed))

    data = folder/"data"
    ca = data/"certs/ca.crt"
    rules = folder/"rules.txt"
    with http.server.ThreadingHTTPServer((HOST, 0), Echo) as origin:
        threading.Thread(target=origin.serve_forever, daemon=True).start()
        fixture = ROOT / "e2e-tests/rules/udp_tunnels/inspection.txt"
        rules.write_text(fixture.read_text().replace("__HTTP_PORT__", str(origin.server_port)))
        check_standalone(folder, binary, rules)
        args = [binary, "start", "--port", str(admin), "--vpn", "--vpn-bind", HOST, "--vpn-name", HOST,
                "--rules-file", rules, "--no-system-proxy"]
        env = dict(BIFROST_DATA_DIR=str(data), BIFROST_DISABLE_TRAY="1",
                   BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1")
        ports = {p+"_port": free_port() for p in PROTOCOLS}
        cli = []
        for key, value in ports.items():
            cli += ["--https" if key == "https_port" else "--"+key.replace("_", "-"), str(value)]
        with running(folder, args+cli, admin, **env):
            assert api(admin, "/config/vpn") == dict(mode="vpn", ports=ports)
            check_listeners(ports)
            assert (data/"vpn/credentials.json").stat().st_mode & 0o077 == 0
            busy = dict(ports, https_port=origin.server_port)
            api(admin, "/config/vpn", dict(expected=ports, ports=busy), 409)
            updated = {k: free_port() for k in ports}
            api(admin, "/config/vpn", dict(expected=ports, ports=updated))
            api(admin, "/config/vpn", dict(expected=ports, ports=busy), 409)
            assert api(admin, "/config/vpn")["ports"] == updated
            check_listeners(updated)
            print("PASS six managed ports, conflict rollback and stale update", flush=True)
            check_https_proxy(data, updated["https_port"])
            before = (data/"vpn/credentials.json").read_bytes()
        with running(folder, args, admin, **env):
            assert before == (data/"vpn/credentials.json").read_bytes()
            assert api(admin, "/config/vpn")["ports"] == updated
            check_listeners(updated)
            api(admin, "/config/tls", dict(enable_tls_interception=True))
            print("PASS persisted ports, credentials and runtime TLS switch", flush=True)
            for p in PROTOCOLS[1:]:
                with client(folder, sb, p, updated) as local:
                    for enabled, excluded, expected in [(False, [], 200), (True, ["relay.test"], 200),
                                                        (True, [], 451)]:
                        api(admin, "/config/tls", dict(enable_tls_interception=enabled, intercept_exclude=excluded))
                        relay(local, origin.server_port, expected)
                    print("PASS", p, "off, excluded and enabled", flush=True)
                    for transport in (None, ca):
                        for path in ("blocked", "echo"):
                            request(local, transport, path)
                        print("PASS", p, "HTTPS" if transport else "HTTP", "451 + rewrite", flush=True)
                    http2(local, ca)
                    print("PASS", p, "HTTP/2, two concurrent streams", flush=True)
                    quic(local, ca)
                    print("PASS", p, "native HTTP/3, dual streams + 512 KiB verified", flush=True)
            time.sleep(.3)
            records = api(admin, "/traffic?limit=200")["records"]
            recorded = {r.get("lp") for r in records if NAME in str(r) and "echo" in str(r)}
            expected = {updated[p+"_port"] for p in PROTOCOLS[1:]}
            assert expected <= recorded, (expected, recorded, list(records[0]) if records else [])
            print("PASS decoded traffic records")
        origin.shutdown()
    # The CLI's macOS diagnostics helper can outlive its parent briefly.
    # Wait until cleanup of its isolated directory can complete safely.
    time.sleep(.6)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O so validation is enabled")
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-vpn-", dir=ROOT) as tmp:
        run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(), Path(os.environ["SING_BOX_BIN"]).resolve())
