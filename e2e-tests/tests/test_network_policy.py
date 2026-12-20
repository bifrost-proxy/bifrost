#!/usr/bin/env python3
"""Loopback network policy regressions. Requires h2 and aioquic for the local DNS origins."""
import argparse
import json
import hashlib
import os
import secrets
import socket
import socketserver
import ssl
import struct
import tempfile
import threading
import time
import urllib.request
from contextlib import ExitStack, contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

from test_sing_box_encrypted import HOST, ROOT, bifrost, certificate, free_port, read_exact

BIN = Path(os.environ.get("BIFROST_BIN", ROOT / "target/release/bifrost")).resolve()
HTTP = urllib.request.build_opener(urllib.request.ProxyHandler({}))


@contextmanager
def chain(protocol, rules, ca=None, args=()):
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-policy-") as root, ExitStack() as stack:
        options = {}
        for role in (["exit", "local"] if protocol != "plain" else ["local"]):
            folder = Path(root, role)
            folder.mkdir()
            listen = free_port()
            config = options.copy()
            if ca:
                config["SSL_CERT_FILE"] = ca
            text = rules
            if role == "exit":
                port = free_port()
                key = secrets.token_hex(16)
                if protocol == "trojan":
                    config.update(BIFROST_TROJAN_LISTEN=f"{HOST}:{port}", BIFROST_TROJAN_NAME=HOST,
                                  BIFROST_TROJAN_PASSWORD=key)
                else:
                    config.update(BIFROST_SS_LISTEN=f"{HOST}:{port}", BIFROST_SS_METHOD="aes-128-gcm",
                                  BIFROST_SS_PASSWORD=key)
            elif protocol != "plain":
                text = f'* {options["BIFROST_PROXY_NEXT_ENDPOINT"]}?env=NEXT\n'
            source = folder / "rules"
            source.write_text(text)
            stack.enter_context(bifrost(folder, BIN, listen, "--rules-file", str(source), *args,
                                        log_level="warn", **config))
            if role == "exit":
                options.update(BIFROST_PROXY_NEXT_ENDPOINT=f"{protocol}://{HOST}:{port}",
                               BIFROST_PROXY_NEXT_PASSWORD=key)
                if protocol == "trojan":
                    cert = (folder / "data/trojan/ca.crt").read_text()
                    pin = hashlib.sha256(ssl.PEM_cert_to_DER_cert(cert)).hexdigest()
                    options["BIFROST_PROXY_NEXT_PIN"] = "ca-sha256=" + pin
                else:
                    options["BIFROST_PROXY_NEXT_METHOD"] = "aes-128-gcm"
        yield listen


def address(name, port):
    if name == HOST:
        prefix = b"\1" + socket.inet_aton(name)
    else:
        prefix = bytes([3, len(name)]) + name.encode()
    return prefix + port.to_bytes(2, "big")


def headers(sock):
    buf = bytearray()
    while not buf.endswith(b"\r\n\r\n"):
        assert len(buf) < 8192
        buf.extend(read_exact(sock, 1))
    return bytes(buf)


@contextmanager
def connect(proxy, host, port, kind="socks"):
    with socket.create_connection((HOST, proxy), timeout=4) as client:
        if kind == "connect":
            dst = f"{host}:{port}"
            client.sendall(f"CONNECT {dst} HTTP/1.1\r\nHost: {dst}\r\n\r\n".encode())
            if b" 200 " not in headers(client):
                raise ConnectionError("CONNECT rejected")
        else:
            client.sendall(b"\5\1\0")
            assert read_exact(client, 2) == b"\5\0"
            client.sendall(b"\5\3\0\1" + bytes(6) if kind == "udp" else b"\5\1\0" + address(host, port))
            reply = read_exact(client, 4)
            if reply[:3] != b"\5\0\0" or reply[3] not in (1, 4):
                raise ConnectionError(f"SOCKS rejected ({reply[1]})")
            reply += read_exact(client, 6 if reply[3] == 1 else 18)
        if kind == "udp":
            with socket.socket(type=socket.SOCK_DGRAM) as sender:
                sender.settimeout(3)
                sender.sendto(bytes(3) + address(host, port) + b"QRY", (HOST, int.from_bytes(reply[-2:], "big")))
                yield sender
        else:
            yield client


def echo(proxy, name, kind, family=socket.AF_INET, override=None, *, after_reply=None):
    sock_type = socket.SOCK_DGRAM if kind == "udp" else socket.SOCK_STREAM
    with socket.socket(family, sock_type) as origin:
        origin.bind(("::1" if family == socket.AF_INET6 else HOST, 0))
        origin.settimeout(3)
        port = origin.getsockname()[1]
        if kind != "udp":
            origin.listen()
        with connect(proxy, name, override or port, kind) as client:
            if kind == "udp":
                data, src = origin.recvfrom(4096)
                assert data == b"QRY"
                origin.sendto(b"ANS", src)
                assert client.recv(4096).endswith(b"ANS")
            else:
                client.sendall(b"QRY")
                with origin.accept()[0] as peer:
                    peer.settimeout(3)
                    assert read_exact(peer, 3) == b"QRY"
                    peer.sendall(b"ANS")
                    assert read_exact(client, 3) == b"ANS"
                    if after_reply is not None:
                        # The reply must arrive before waiting for diagnostics.
                        # Keep the tuple live until the background sample ends.
                        after_reply()


class Dns(socketserver.BaseRequestHandler):
    def answer(self, packet):
        end = packet.index(0, 12) + 5
        qtype = int.from_bytes(packet[end-4:end-2], "big")
        self.server.queries.append(qtype)
        v6 = self.server.dual and qtype == 28
        ip = socket.inet_pton(socket.AF_INET6, "::1") if v6 else socket.inet_aton(HOST)
        count = int(not self.server.nx and (v6 or qtype == 1))
        flags = 0x8183 if self.server.nx else 0x8180
        body = packet[:2] + struct.pack("!HHHHH", flags, 1, count, 0, 0) + packet[12:end]
        if count:
            body += b"\xc0\x0c" + struct.pack("!HHIH", qtype, 1, 1, len(ip)) + ip
        return body

    def doh(self, sock):
        import h2.config
        import h2.connection
        import h2.events
        conn = h2.connection.H2Connection(config=h2.config.H2Configuration(client_side=False))
        conn.initiate_connection()
        sock.sendall(conn.data_to_send())
        streams = {}
        while data := sock.recv(65536):
            for event in conn.receive_data(data):
                if isinstance(event, h2.events.RequestReceived):
                    request = dict(event.headers)
                    if request[b":method"] == b"GET" and request[b":path"] == b"/":
                        streams[event.stream_id] = None
                        continue
                    assert request[b":method"] == b"POST" and request[b":path"] == b"/dns-query"
                    streams[event.stream_id] = bytearray()
                if isinstance(event, h2.events.DataReceived):
                    streams[event.stream_id].extend(event.data)
                if isinstance(event, h2.events.StreamEnded):
                    packet = streams.pop(event.stream_id)
                    if packet is None:
                        conn.send_headers(event.stream_id, [(b":status", b"404")], end_stream=True)
                        continue
                    body = self.answer(packet)
                    conn.send_headers(event.stream_id, [(b":status", b"200"), (b"content-type", b"application/dns-message"),
                                                         (b"content-length", str(len(body)).encode())])
                    conn.send_data(event.stream_id, body, end_stream=True)
            sock.sendall(conn.data_to_send())

    def handle(self):
        if isinstance(self.request, tuple):
            data, sock = self.request
            sock.sendto(self.answer(data), self.client_address)
            return
        self.request.settimeout(5)
        try:
            stream = self.request
            if self.server.mode != "tcp":
                stream = self.server.ctx.wrap_socket(stream, server_side=True)
            with stream as sock:
                if self.server.mode == "https":
                    return self.doh(sock)
                while True:
                    size = int.from_bytes(read_exact(sock, 2), "big")
                    reply = self.answer(read_exact(sock, size))
                    sock.sendall(len(reply).to_bytes(2, "big") + reply)
        except (OSError, ConnectionError):
            return


@contextmanager
def serve(server):
    thread = threading.Thread(target=server.serve_forever, args=(0.05,), daemon=True)
    thread.start()
    try:
        yield server.server_address[1]
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=2)


def quic_dns():
    import asyncio
    from aioquic.asyncio import serve as serve_quic, QuicConnectionProtocol
    from aioquic.h3.connection import H3Connection
    from aioquic.h3.events import DataReceived, HeadersReceived
    from aioquic.quic.configuration import QuicConfiguration
    from aioquic.quic.events import StreamDataReceived, ProtocolNegotiated

    class Resolver(QuicConnectionProtocol):
        def __init__(self, *args, **kwargs):
            super().__init__(*args, **kwargs)
            self.server = self
            self.dual = self.nx = False
            self.queries = queries
            self.buffers = {}
            self.http = None

        def quic_event_received(self, event):
            if isinstance(event, ProtocolNegotiated) and event.alpn_protocol == "h3":
                self.http = H3Connection(self._quic)
            if self.http:
                for part in self.http.handle_event(event):
                    if isinstance(part, HeadersReceived):
                        headers = dict(part.headers)
                        assert headers[b":method"] == b"POST" and headers[b":path"] == b"/dns-query"
                    elif isinstance(part, DataReceived):
                        self.buffers.setdefault(part.stream_id, bytearray()).extend(part.data)
                        if part.stream_ended:
                            body = Dns.answer(self, bytes(self.buffers.pop(part.stream_id)))
                            self.http.send_headers(part.stream_id, [(b":status", b"200"),
                                                                    (b"content-type", b"application/dns-message"),
                                                                    (b"content-length", str(len(body)).encode())])
                            self.http.send_data(part.stream_id, body, end_stream=True)
            elif isinstance(event, StreamDataReceived):
                self.buffers.setdefault(event.stream_id, bytearray()).extend(event.data)
                if event.end_stream:
                    message = self.buffers.pop(event.stream_id)
                    assert len(message) == 2 + int.from_bytes(message[:2], "big")
                    body = Dns.answer(self, message[2:])
                    self._quic.send_stream_data(event.stream_id, len(body).to_bytes(2, "big") + body, end_stream=True)

    def check():
        rules = f"*.test dns://{mode}://{HOST}:{port}\n"
        for proto in ["plain", "trojan", "shadowsocks"]:
            with chain(proto, rules, tls["certificate_path"]) as proxy:
                for kind in ["socks", "connect", "udp"]:
                    start = len(queries)
                    echo(proxy, f"{kind}.test", kind)
                    assert 1 in queries[start:]
                    print("PASS", mode, proto, kind, flush=True)
        start = len(queries)
        with chain("plain", rules) as proxy:
            no_direct(proxy, "untrusted.test", "socks")
        assert len(queries) == start
        print("PASS untrusted", mode, flush=True)

    async def run():
        config = QuicConfiguration(is_client=False, alpn_protocols=["doq" if mode == "quic" else "h3"])
        config.load_cert_chain(tls["certificate_path"], tls["key_path"])
        server = await serve_quic(HOST, port, configuration=config, create_protocol=Resolver)
        try:
            await asyncio.to_thread(check)
        finally:
            server.close()

    with tempfile.TemporaryDirectory() as root:
        tls, _ = certificate(Path(root))
        for mode in ("quic", "h3"):
            port = free_port()
            queries = []
            asyncio.run(run())


def dns_matrix():
    import h2
    with tempfile.TemporaryDirectory() as root:
        tls, _ = certificate(Path(root))
        for mode in ["udp", "tcp", "tls", "https"]:
            server = socketserver.ThreadingUDPServer if mode == "udp" else socketserver.ThreadingTCPServer
            dns = server((HOST, 0), Dns)
            dns.daemon_threads = True
            dns.queries = []
            dns.nx = dns.dual = False
            dns.mode = mode
            dns.ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
            dns.ctx.load_cert_chain(tls["certificate_path"], tls["key_path"])
            if mode == "https":
                dns.ctx.set_alpn_protocols(["h2"])
            with serve(dns) as port:
                endpoint = f"{HOST}:{port}" if mode == "udp" else f"{mode}://{HOST}:{port}"
                rules = f"*.test dns://{endpoint}\n"
                for protocol in ["plain", "trojan", "shadowsocks"]:
                    with chain(protocol, rules, tls["certificate_path"]) as proxy:
                        for kind in ["socks", "connect", "udp"]:
                            start = len(dns.queries)
                            echo(proxy, kind + ".test", kind)
                            assert 1 in dns.queries[start:]
                            print("PASS", mode, protocol, kind, flush=True)
                if mode == "udp":
                    dns.dual = True
                    for proto in ["plain", "trojan", "shadowsocks"]:
                        with chain(proto, rules) as proxy:
                            for family in [socket.AF_INET, socket.AF_INET6]:
                                for kind in ["socks", "connect"]:
                                    echo(proxy, "dual.test", kind, family)
                                    print("PASS dual", proto, family.name, kind, flush=True)
                    dns.dual = False
                    with chain("plain", rules) as proxy:
                        echo(proxy, "ttl.test", "socks")
                        start = len(dns.queries)
                        echo(proxy, "ttl.test", "socks")
                        assert len(dns.queries) == start
                        time.sleep(1.2)
                        dns.nx = True
                        no_direct(proxy, "ttl.test", "socks")
                        assert len(dns.queries) > start
                        print("PASS TTL and negative response", flush=True)
                if mode in ("tls", "https"):
                    start = len(dns.queries)
                    with chain("plain", rules) as proxy:
                        no_direct(proxy, "untrusted.test", "socks")
                    assert len(dns.queries) == start
                    print("PASS untrusted", mode, flush=True)


def no_direct(proxy, host, kind):
    with socket.socket(type=socket.SOCK_DGRAM if kind == "udp" else socket.SOCK_STREAM) as origin:
        origin.bind((HOST, 0))
        origin.settimeout(0.5)
        if kind != "udp":
            origin.listen()
        try:
            with connect(proxy, host, origin.getsockname()[1], kind) as client:
                if kind != "udp":
                    client.sendall(b"QRY")
                try:
                    assert not client.recv(1)
                except (ConnectionError, TimeoutError):
                    pass
        except (ConnectionError, TimeoutError):
            pass
        try:
            if kind == "udp":
                origin.recv(2048)
            else:
                origin.accept()
        except TimeoutError:
            return
        raise AssertionError("forbidden direct packet reached origin")


class Lists(BaseHTTPRequestHandler):
    content = b"one.test\n*.suffix.test\n192.0.2.0/24\n"
    version = 0

    def do_GET(self):
        data = Lists.content
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)
        Lists.version += 1

    def log_message(self, *args):
        pass


class Exit(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(3)
        try:
            request = headers(self.request)
        except (OSError, ConnectionError):
            return  # A health check connects without sending an application request.
        assert request.startswith(b"CONNECT ")
        self.request.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        if read_exact(self.request, 3) == b"QRY":
            self.request.sendall(self.server.label)


class Node(socketserver.ThreadingTCPServer):
    daemon_threads = True
    allow_reuse_address = True

    def __init__(self, label, port=0):
        self.label = label
        super().__init__((HOST, port), Exit)


def selected(proxy, name):
    try:
        with connect(proxy, name, 80) as client:
            client.sendall(b"QRY")
            return read_exact(client, 1)
    except (ConnectionError, TimeoutError, OSError):
        return None


def wait_for(predicate, description, timeout=14):
    end = time.monotonic() + timeout
    while time.monotonic() < end:
        if predicate():
            print("PASS", description, flush=True)
            return
        time.sleep(0.2)
    raise AssertionError(description)


def admin(proxy, path, data=None, method=None):
    request = urllib.request.Request(f"http://{HOST}:{proxy}/_bifrost/api/{path}",
                                     data=json.dumps(data).encode() if data is not None else None,
                                     headers={"Content-Type": "application/json"}, method=method)
    with HTTP.open(request, timeout=3) as response:
        return json.loads(response.read() or b"null")


def settled_lookups(port):
    # A quiet interval alone could miss a worker that is still queued.
    deadline = time.monotonic() + 6
    previous = admin(port, "diagnostics/process-resolver")["lookup_requests_total"]
    while time.monotonic() < deadline:
        time.sleep(0.25)
        counts = admin(port, "diagnostics/process-resolver")
        completed = counts["background_resolved_total"] + counts["background_unknown_total"]
        current = counts["lookup_requests_total"]
        if current == previous and counts["background_started_total"] == completed:
            return current
        previous = current
    raise AssertionError("process lookups did not settle before the next request")


def hot_reload_attribution():
    def lookups():
        return admin(proxy, "diagnostics/process-resolver")["lookup_requests_total"]

    def traffic():
        for kind in ["socks", "connect"]:
            echo(proxy, HOST, kind, after_reply=lambda: settled_lookups(proxy))
        return lookups()

    def assert_mode(expected):
        config = admin(proxy, "config/performance")["traffic"]
        assert config["process_attribution_source"] == "rule"
        assert config["process_attribution_effective"] == expected

    # Disable optional app-based TLS policy in this isolated process only,
    # then require it explicitly to prove it takes priority over display settings.
    args = ("--app-intercept-include", "", "--app-intercept-exclude", "")
    with chain("plain", "disable://processInfo\n", args=args) as proxy:
        assert_mode("policy-only")
        assert traffic() == 0
        admin(proxy, "rules", {"name": "show_process", "content": "enable://processInfo", "enabled": True})
        assert_mode("full")
        assert traffic() > 0
        previous = settled_lookups(proxy)
        admin(proxy, "rules/show_process", method="DELETE")
        assert_mode("policy-only")
        assert traffic() == previous
        print("PASS display process lookups off, on, off", flush=True)
    with chain("plain", "disable://processInfo\n", args=(*args[:-1], "NonMatchingApp*")) as proxy:
        echo(proxy, HOST, "connect")
        assert lookups() > 0
        print("PASS required application TLS policy lookup", flush=True)


def hot_reload():
    hot_reload_attribution()
    with serve(Node(b"S")) as node, chain("plain", "disable://processInfo\n") as proxy:
        text = (f"disable://autoSelect\nlocal node://http://{HOST}:{node}\n"
                "enable://sniff\nreload.test select://local\n"
                "geo subscribe://https://rules.example.test/domains|3600\n"
                "set://geo dns://https://resolver.test/dns-query?ip=127.0.0.1\n")
        valid = admin(proxy, "rules/validate", {"content": text})
        assert not valid["errors"], valid
        for bad in ["enable://noSuchFeature", "* disable://processInfo", "host.test dns://tcp://no",
                    "host.test dns://https://resolver.test/dns-query", "bad subscribe://http://example.test/list"]:
            assert admin(proxy, "rules/validate", {"content": bad})["errors"], bad
        print("PASS WebUI validation API", flush=True)
        payload = {"name": "hot_policy", "enabled": True, "content": text.split("geo subscribe")[0]}
        admin(proxy, "rules", payload)
        wait_for(lambda: selected(proxy, "reload.test") == b"S", "stored rules published")
        admin(proxy, "rules/hot_policy", method="DELETE")
        wait_for(lambda: selected(proxy, "reload.test") is None, "stored rules removed")
        echo(proxy, HOST, "socks")
        print("PASS same process direct after reload", flush=True)


def routing():
    with serve(ThreadingHTTPServer((HOST, 0), Lists)) as source, ExitStack() as exits:
        with chain("plain", f"disable://subscription\nworld subscribe://http://{HOST}:{source}/list|2\n"
                            "set://world select://missing\n") as proxy:
            start = Lists.version
            no_direct(proxy, HOST, "socks")
            assert Lists.version == start == 0
            print("PASS disabled subscription, cold set blocks direct", flush=True)
        with chain("plain", "* select://missing\n") as proxy:
            for kind in ("socks", "connect", "udp"):
                no_direct(proxy, HOST, kind)
                print("PASS unavailable group rejects", kind, flush=True)
        servers = {name: Node(name) for name in (b"A", b"B")}
        ports = {name: exits.enter_context(serve(server)) for name, server in servers.items()}
        rules = (
            "disable://processInfo\n"
            "enable://subscription,autoSelect\n"
            f"world subscribe://http://{HOST}:{source}/list|2\n"
            f"pool node://http://{HOST}:{ports[b'A']}\n"
            f"pool node://http://{HOST}:{ports[b'B']}\n"
            "set://world select://pool\n"
        )
        with chain("plain", rules) as proxy:
            wait_for(lambda: selected(proxy, "one.test") in servers, "subscription and selection ready")
            chosen = selected(proxy, "one.test")
            assert selected(proxy, "a.suffix.test") == chosen
            assert selected(proxy, "192.0.2.5") == chosen
            echo(proxy, HOST, "socks")
            print("PASS suffix, CIDR, unmatched local direct", flush=True)
            url = f"http://{HOST}:{proxy}/_bifrost/api/diagnostics/process-resolver"
            with HTTP.open(url, timeout=3) as response:
                assert json.load(response)["lookup_requests_total"] == 0
            print("PASS standalone disable processInfo", flush=True)
            old_version = Lists.version
            Lists.content = b"two.test\n* proxy://invalid.example\n"
            wait_for(lambda: Lists.version > old_version, "invalid subscription fetched")
            time.sleep(0.3)
            assert selected(proxy, "one.test") == chosen
            print("PASS invalid update retained previous snapshot", flush=True)
            Lists.content = b"two.test\n127.0.0.1/32\n"
            wait_for(lambda: selected(proxy, "two.test") == chosen, "valid replacement applied")
            assert selected(proxy, "one.test") is None
            print("PASS old match removed", flush=True)
            servers[chosen].shutdown()
            servers[chosen].server_close()
            other = next(item for item in servers if item != chosen)
            wait_for(lambda: selected(proxy, "two.test") == other, "selection moved to surviving exit")
            servers[other].shutdown()
            servers[other].server_close()
            time.sleep(5.5)
            assert selected(proxy, "two.test") is None
            no_direct(proxy, HOST, "socks")
            print("PASS all nodes down, reachable origin not contacted", flush=True)
            exits.enter_context(serve(Node(chosen, ports[chosen])))
            wait_for(lambda: selected(proxy, "two.test") == chosen, "restored exit rejoined")
        with chain("plain", f"disable://autoSelect\npool node://http://{HOST}:{ports[chosen]}\n* select://pool\n") as proxy:
            assert selected(proxy, "one.test") == chosen
            print("PASS fixed first node", flush=True)


def encrypted_selection():
    """Only the correct exit knows the rewrite, so accidental direct traffic cannot pass."""
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-three-") as root, ExitStack() as stack:
        def start(role, text, **settings):
            directory = Path(root, role)
            directory.mkdir()
            source = directory / "policy"
            source.write_text(text)
            port = free_port()
            stack.enter_context(bifrost(directory, BIN, port, "--rules-file", str(source),
                                        log_level="warn", **settings))
            return port

        class World(Lists):
            def do_GET(self):
                data = b"intl.test\nai.test\n"
                self.send_response(200)
                self.send_header("Content-Length", str(len(data)))
                self.end_headers()
                self.wfile.write(data)

        source = stack.enter_context(serve(ThreadingHTTPServer((HOST, 0), World)))
        sg, hk = free_port(), free_port()
        sg_key, hk_key = secrets.token_hex(16), secrets.token_hex(16)
        start("sg", f"ai.test host://{HOST}\n", BIFROST_SS_LISTEN=f"{HOST}:{sg}",
              BIFROST_SS_METHOD="aes-128-gcm", BIFROST_SS_PASSWORD=sg_key)
        start("hk", f"sg node://shadowsocks://{HOST}:{sg}?env=SG\nai.test select://sg\n"
                    f"intl.test host://{HOST}\n",
              BIFROST_PROXY_SG_ENDPOINT=f"shadowsocks://{HOST}:{sg}", BIFROST_PROXY_SG_METHOD="aes-128-gcm",
              BIFROST_PROXY_SG_PASSWORD=sg_key, BIFROST_TROJAN_LISTEN=f"{HOST}:{hk}",
              BIFROST_TROJAN_NAME=HOST, BIFROST_TROJAN_PASSWORD=hk_key)
        cert = Path(root, "hk/data/trojan/ca.crt").read_text()
        pin = hashlib.sha256(ssl.PEM_cert_to_DER_cert(cert)).hexdigest()
        proxy = start("local", f"world subscribe://http://{HOST}:{source}/list|2\n"
                      f"hk node://trojan://{HOST}:{hk}?env=HK\nset://world select://hk\n"
                      f"local.test host://{HOST}\n",
                      BIFROST_PROXY_HK_ENDPOINT=f"trojan://{HOST}:{hk}",
                      BIFROST_PROXY_HK_PASSWORD=hk_key, BIFROST_PROXY_HK_PIN="ca-sha256=" + pin)

        def ready():
            try:
                echo(proxy, "ai.test", "socks")
                return True
            except (OSError, ConnectionError):
                return False

        wait_for(ready, "three Bifrost instances ready")
        for name, path in [("local.test", "local"), ("intl.test", "local-hk"), ("ai.test", "local-hk-sg")]:
            for kind in ["socks", "connect", "udp"]:
                echo(proxy, name, kind)
                print("PASS", path, kind, flush=True)


def forwarding():
    with serve(Node(b"T")) as node:
        for proto in ["plain", "trojan", "shadowsocks"]:
            with chain(proto, f"* proxy://{HOST}:{node}\n") as proxy:
                assert selected(proxy, HOST) == b"T"
                no_direct(proxy, HOST, "udp")
                print("PASS no UDP direct fallback", proto, flush=True)
            with socket.socket(socket.AF_INET6, socket.SOCK_DGRAM) as target:
                target.bind(("::1", 0))
                target.settimeout(4)
                rules = f"udp.test host://[::1]:{target.getsockname()[1]}\n"
                with chain(proto, rules) as proxy, connect(proxy, "udp.test", 53, "udp") as sender:
                    data, client = target.recvfrom(4096)
                    assert data == b"QRY"
                    target.sendto(b"ANS", client)
                    assert sender.recv(4096).endswith(b"ANS")
                    print("PASS IPv6 UDP rewrite", proto, flush=True)
    for proto in ["trojan", "shadowsocks"]:
        for enabled in [True, False]:
            for kind in ["http", "tls"]:
                payload = b"GET / HTTP/1.1\r\nHost: target.test\r\n\r\n"
                if kind == "tls":
                    buf = ssl.MemoryBIO()
                    obj = ssl.create_default_context().wrap_bio(ssl.MemoryBIO(), buf, server_hostname="target.test")
                    try:
                        obj.do_handshake()
                    except ssl.SSLWantReadError:
                        pass
                    payload = buf.read()
                with socket.socket() as first, socket.socket() as second:
                    for s in [first, second]:
                        s.bind((HOST, 0))
                        s.settimeout(3)
                        s.listen()
                    mode = "enable" if enabled else "disable"
                    rules = f"{mode}://sniff\ntarget.test host://{HOST}:{second.getsockname()[1]}\n"
                    with chain(proto, rules) as proxy, connect(proxy, HOST, first.getsockname()[1]) as client:
                        client.sendall(payload)
                        target = second if enabled else first
                        with target.accept()[0] as peer:
                            peer.settimeout(3)
                            assert read_exact(peer, len(payload)) == payload
                            peer.sendall(b"OK")
                            assert read_exact(client, 2) == b"OK"
                        print("PASS", mode, "sniff", proto, kind, flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["dns", "quic", "routing", "reload", "three", "forwarding", "all"], default="all")
    args = parser.parse_args()
    for case, run in [("dns", dns_matrix), ("quic", quic_dns), ("routing", routing), ("reload", hot_reload), ("three", encrypted_selection), ("forwarding", forwarding)]:
        if args.case in (case, "all"):
            run()
