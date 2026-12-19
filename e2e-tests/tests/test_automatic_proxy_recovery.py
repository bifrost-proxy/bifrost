#!/usr/bin/env python3
"""A listening socket with a broken handshake must not pin a group to a dead exit."""
import hashlib
import secrets
import socket
import socketserver
import ssl
import subprocess
import tempfile
import time
from contextlib import ExitStack
from pathlib import Path

from test_network_policy import BIN, HOST, ROOT, admin, connect, serve, wait_for
from test_sing_box_encrypted import bifrost, certificate, free_port, read_exact


class Exit(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(3)
        # The selector's bare TCP probes have no application data.
        if not self.request.recv(1, socket.MSG_PEEK):
            return
        if self.server.broken:
            self.server.failures += 1
            return
        with self.server.tls.wrap_socket(self.request, server_side=True) as client:
            # Synthetic Trojan CONNECT to our IPv4 trap followed by a one-byte request.
            if read_exact(client, 56) != self.server.expected:
                raise ValueError("unexpected test profile")
            assert read_exact(client, 13) == (
                b"\r\n\x01\x01" + socket.inet_aton(HOST) + self.server.dest.to_bytes(2, "big") + b"\r\n?"
            )
            client.sendall(self.server.tag)


class DirectTrap(socketserver.BaseRequestHandler):
    def handle(self):
        self.server.hits += 1


class CloseDelimited(socketserver.StreamRequestHandler):
    def handle(self):
        self.request.settimeout(3)
        assert self.rfile.readline(512).startswith(b"GET / HTTP/1.")
        while line := self.rfile.readline(512):
            if line == b"\r\n":
                self.request.sendall(b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n" + bytes(range(128)))
                return


def verify_curl_eof():
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-eof-") as tmp, ExitStack() as stack:
        port = stack.enter_context(serve(socketserver.ThreadingTCPServer((HOST, 0), CloseDelimited)))
        proxy = free_port()
        stack.enter_context(bifrost(Path(tmp), BIN, proxy, log_level="error", HOME=tmp))
        body = subprocess.check_output([
            "curl", "--disable", "--silent", "--show-error", "--fail", "--http1.1",
            "--socks5-hostname", f"{HOST}:{proxy}", "--noproxy", "", "--max-time", "3",
            f"http://{HOST}:{port}/",
        ], timeout=5)
        assert body == bytes(range(128))
        print("PASS curl completes a close-delimited HTTP response through SOCKS5")


def run(*, startup, udp=False):
    fixture = ROOT / "e2e-tests/rules/forwarding/automatic_proxy_recovery.txt"
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-recovery-") as tmp, ExitStack() as stack:
        directory = Path(tmp)
        cert, pin = certificate(directory)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert["certificate_path"], cert["key_path"])
        trap = socketserver.ThreadingTCPServer((HOST, 0), DirectTrap)
        trap.hits = 0
        dest = stack.enter_context(serve(trap))
        nodes = {}
        settings = {}
        rules = fixture.read_text()
        for tag in ("A", "B"):
            node = socketserver.ThreadingTCPServer((HOST, 0), Exit)
            node.tag, node.tls = tag.encode(), tls
            node.broken = False
            node.failures = 0
            port = stack.enter_context(serve(node))
            password = secrets.token_hex(24)
            node.expected = hashlib.sha224(password.encode()).hexdigest().encode()
            node.dest = dest
            prefix = f"BIFROST_PROXY_LOOP_{tag}_"
            settings[prefix + "ENDPOINT"] = f"trojan://{HOST}:{port}"
            settings[prefix + "PIN"] = "pin-sha256=" + pin
            settings[prefix + "PASSWORD"] = password
            nodes[node.tag] = node
            rules = rules.replace(f"__{tag}__", str(port))

        proxy = free_port()
        # Install the routing policy before accepting the first connection.
        source = directory / "routes.txt"
        source.write_text(rules)
        args = ["--rules-file", str(source)] if startup else []
        stack.enter_context(bifrost(directory, BIN, proxy, *args, log_level="error", HOME=tmp,
                                    **settings))
        admin(proxy, "proxy/address")
        if not startup:
            # A successful save must never expose the preceding empty policy.
            admin(proxy, "rules", {"name": "recovery", "content": rules, "enabled": True}, "POST")

        def selected(kind):
            try:
                with connect(proxy, HOST, dest, kind) as client:
                    client.sendall(b"?")
                    return read_exact(client, 1)
            except OSError:
                return None

        wait_for(lambda: selected("socks") in nodes, "approved route ready", timeout=6)
        first = selected("socks")
        other = next(tag for tag in nodes if tag != first)
        nodes[first].broken = True
        start = time.monotonic()
        if udp:
            with connect(proxy, HOST, dest, "udp") as sender:
                sender.settimeout(0.5)
                try:
                    sender.recv(1024)
                except TimeoutError:
                    pass
                else:
                    raise AssertionError("failed datagram unexpectedly delivered")
                assert nodes[first].failures == 1
            print("PASS selected UDP tunnel reported TLS failure")
        else:
            assert selected("socks") is None, "failed request was replayed"
        assert selected("socks") == other, "next connection did not use the working exit"
        assert time.monotonic() - start < 2, "waited for a full periodic probe"
        assert nodes[first].failures == 1
        nodes[other].broken = True
        assert selected("connect") is None
        assert selected("socks") is None
        assert nodes[other].failures == 1, "failed exit was immediately reused"
        assert trap.hits == 0
        nodes[first].broken = False
        wait_for(lambda: selected("socks") == first, "recovered exit after cooldown")
        assert trap.hits == 0
        print("PASS TLS failure, fail closed, recovery without direct traffic")


if __name__ == "__main__":
    run(startup=True)
    run(startup=False)
    run(startup=True, udp=True)
    verify_curl_eof()
