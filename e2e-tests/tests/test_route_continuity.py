#!/usr/bin/env python3
"""Loopback checks for effective routes, WebSocket upgrades and subscription restart."""
import socket
import socketserver
import tempfile
from http.server import ThreadingHTTPServer
from pathlib import Path

from test_network_policy import (BIN, HOST, ROOT, Lists, Node, admin, chain, connect,
                                 echo, headers, no_direct, selected, serve, wait_for)
from test_sing_box_encrypted import bifrost, free_port, read_exact


def fixture(name, **ports):
    text = (ROOT / "e2e-tests/rules/forwarding" / (name + ".txt")).read_text()
    for key, port in ports.items():
        text = text.replace(key, str(port))
    return text


class Exit(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(3)
        try:
            request = headers(self.request)
        except (OSError, ConnectionError):
            return  # availability probe
        assert request.startswith(f"CONNECT {HOST}:{self.server.origin} ".encode()), request[:64]
        self.request.sendall(b"HTTP/1.1 200 OK\r\n\r\n")
        if self.request.recv(1, socket.MSG_PEEK) == b"Q":
            assert read_exact(self.request, 3) == b"QRY"
            self.request.sendall(b"A")
            return
        assert headers(self.request).startswith(b"GET /socket ")
        accept_websocket(self.request)


def accept_websocket(conn):
    conn.sendall(b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n"
                 b"Upgrade: websocket\r\nSec-WebSocket-Accept: s3pPLMBiTxaQ9kYGzzhZRbK+xOo=\r\n\r\n")
    assert read_exact(conn, 7) == b"\x81\x81abcd0"
    conn.sendall(b"\x81\x01A")


class Rewritten(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(3)
        request = headers(self.request)
        assert request.startswith(b"GET /socket ")
        assert b"x-ws-rule: present" in request.lower()
        accept_websocket(self.request)


def websocket(proxy, origin):
    with socket.create_connection((HOST, proxy), timeout=3) as client:
        addr = f"{HOST}:{origin}"
        client.sendall((f"GET http://{addr}/socket HTTP/1.1\r\nHost: {addr}\r\n"
                        "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n"
                        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").encode())
        if b" 101 " not in headers(client):
            return False
        client.sendall(b"\x81\x81abcd0")
        assert read_exact(client, 3) == b"\x81\x01A"
        return True


class Trap(socketserver.BaseRequestHandler):
    def handle(self):
        self.server.direct += 1


def routes():
    trap = socketserver.ThreadingTCPServer((HOST, 0), Trap)
    trap.direct = 0
    upstream = socketserver.ThreadingTCPServer((HOST, 0), Exit)
    with serve(trap) as origin, serve(upstream) as port:
        upstream.origin = origin
        text = fixture("route_continuity", ORIGIN=origin, EXIT=port)
        with chain("plain", text) as proxy:
            with connect(proxy, HOST, origin, "connect") as client:
                client.sendall(b"QRY")
                assert read_exact(client, 1) == b"A"
            print("PASS tunnel override delivered through the intended exit")
            wait_for(lambda: websocket(proxy, origin), "WS upgrade and text frame reached the HTTP fallback exit")
            admin(proxy, "rules", dict(name="unrelated", enabled=True, content="disable://processInfo"))
            assert websocket(proxy, origin)
            print("PASS immediate WS after unrelated rule publication")
        with chain("plain", text.replace("select://web", "select://missing")) as proxy:
            try:
                assert not websocket(proxy, origin)
            except ConnectionError:
                pass
        with serve(socketserver.ThreadingTCPServer((HOST, 0), Rewritten)) as target:
            rules = fixture("websocket_host_fallback", ORIGIN=origin, REWRITTEN=target)
            with chain("plain", rules) as proxy:
                assert websocket(proxy, origin)
                print("PASS WS header preserved on the rewritten HTTP target")
        assert trap.direct == 0, trap.direct
        print("PASS unavailable fallback blocked, zero direct connections")


def restart():
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-cache-") as tmp, serve(Node(b"A")) as port:
        directory, proxy = Path(tmp), free_port()
        file = directory / "policy"
        def start():
            return bifrost(directory, BIN, proxy, "--rules-file", str(file), HOME=tmp)
        with serve(ThreadingHTTPServer((HOST, 0), Lists)) as source:
            text = fixture("subscription_restart", SOURCE=source, EXIT=port)
            file.write_text(text)
            with start():
                wait_for(lambda: selected(proxy, "one.test") == b"A", "subscription applied")
                wait_for(lambda: any((directory / "data/route-sets").glob("*.set")), "snapshot saved")
        with start():
            assert selected(proxy, "one.test") == b"A"
            echo(proxy, HOST, "socks")
            print("PASS offline restart, selected and direct paths")
        file.write_text(text.replace("/list", "/different"))
        with start():
            no_direct(proxy, HOST, "socks")
            assert selected(proxy, "one.test") is None
            print("PASS different source cannot inherit stale policy")


if __name__ == "__main__":
    routes()
    restart()
