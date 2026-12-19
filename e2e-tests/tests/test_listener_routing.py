#!/usr/bin/env python3
"""Exercise the public CLI, SOCKS, HTTPS and traffic API on loopback only."""
import base64
import http.client
import os
import secrets
import socket
import socketserver
import ssl
import subprocess
import tempfile
from contextlib import ExitStack
from http.server import ThreadingHTTPServer
from pathlib import Path

from test_network_policy import (BIN, HOST, Node, admin, chain, connect, echo, headers,
                                 selected, serve, wait_for)
from test_process_attribution import FULL, KEY, POLICY, Origin, check_tunnels, cli, expect
from test_route_continuity import Rewritten, fixture, websocket
from test_sing_box_encrypted import bifrost, certificate, free_port, read_exact


class ProfileProxy(socketserver.BaseRequestHandler):
    def handle(self):
        self.request.settimeout(4)
        with ExitStack() as stack:
            conn = self.request
            if self.server.tls:
                conn = stack.enter_context(self.server.tls.wrap_socket(conn, server_side=True))
            request = headers(conn).split(b"\r\n")
            assert request[0].startswith(b"CONNECT " + self.server.name + b":443 ")
            assert any(line.lower().startswith(b"proxy-authorization: ")
                       and line.split(b": ", 1)[1] == self.server.auth for line in request)
            conn.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            assert read_exact(conn, 3) == b"QRY"
            conn.sendall(b"ANS")


def temporary_port(root, proxy):
    port = free_port()
    env = dict(os.environ, HOME=str(root), BIFROST_DATA_DIR=str(root / "data"),
               BIFROST_DISABLE_TRAY="1", BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1")

    def command(*args):
        subprocess.run([BIN, "--port", str(proxy), "port", *args], cwd=root, env=env,
                       check=True, timeout=12, stdout=subprocess.DEVNULL)

    cli(root, proxy, "set", KEY, POLICY)
    expect(proxy, POLICY, POLICY, "settings")
    command("bind", "--port", str(port), "--rule-file", str(root / "routes.txt"))
    try:
        check_tunnels(port, False, admin_port=proxy)
        cli(root, proxy, "set", KEY, FULL)
        expect(proxy, FULL, FULL, "settings")
        check_tunnels(port, True, admin_port=proxy)
        command("update", str(port), "--rule-text", "disable://processInfo")
        expect(proxy, FULL, FULL, "settings")
        check_tunnels(port, False, admin_port=proxy)
        print("PASS temporary override leaves main listener settings intact")
    finally:
        command("destroy", str(port))


def https_records(root, proxy, secure, origin, auth):
    context = ssl.create_default_context(cafile=str(root / "data/https-proxy/ca.crt"))
    # Cover the same strict certificate checks on Python versions before 3.13.
    context.verify_flags |= ssl.VERIFY_X509_STRICT
    addr = f"{HOST}:{origin}"
    conn = http.client.HTTPSConnection(HOST, secure, context=context, timeout=4)
    try:
        conn.request("GET", f"http://{addr}/record", headers={"Proxy-Authorization": auth.decode()})
        response = conn.getresponse()
        assert response.status == 200 and response.read() == b"/record"
    finally:
        conn.close()
    with socket.create_connection((HOST, secure), timeout=4) as tcp:
        with context.wrap_socket(tcp, server_hostname=HOST) as client:
            client.sendall((f"CONNECT {addr} HTTP/1.1\r\nHost: {addr}\r\n"
                            f"Proxy-Authorization: {auth.decode()}\r\n\r\n").encode())
            assert b" 200 " in headers(client)
            client.sendall(f"GET /tunnel HTTP/1.1\r\nHost: {addr}\r\nConnection: close\r\n\r\n".encode())
            assert b" 200 " in headers(client)
            assert read_exact(client, 7) == b"/tunnel"

    def recorded():
        rows = admin(proxy, f"traffic?listener_port={secure}&limit=100")["records"]
        if not {"GET", "CONNECT"} <= {r["m"] for r in rows}:
            return False
        return all(r["lp"] == secure and
                   admin(proxy, "traffic/" + r["id"])["listener_port"] == secure for r in rows)

    wait_for(recorded, "HTTPS GET and CONNECT use the bound listener in filters and details")


def effective_rewrites():
    # Reserve the standby port for the entire test without accepting connections.
    with socket.socket() as standby, ExitStack() as stack:
        standby.bind((HOST, 0))
        active = stack.enter_context(serve(Node(b"A")))
        origin = stack.enter_context(serve(ThreadingHTTPServer((HOST, 0), Origin)))
        ws = stack.enter_context(serve(socketserver.ThreadingTCPServer((HOST, 0), Rewritten)))
        rules = fixture("effective_rewrite", STANDBY_PORT=standby.getsockname()[1],
                        ACTIVE_PORT=active, ORIGIN_PORT=origin, WS_PORT=ws)
        for protocol in ("plain", "shadowsocks", "trojan"):
            with chain(protocol, rules) as proxy:
                wait_for(lambda: selected(proxy, "selected.test") == b"A",
                         f"{protocol} selected exit serves requests without rewrites")
                if protocol == "plain":
                    conn = http.client.HTTPConnection(HOST, proxy, timeout=4)
                    try:
                        conn.request("GET", "http://web.test/rewritten")
                        response = conn.getresponse()
                        assert response.status == 200 and response.read() == b"/rewritten"
                    finally:
                        conn.close()
                    print("PASS HTTP reached the rewritten origin")
                    assert websocket(proxy, origin)
                    print("PASS WebSocket used the HTTP rewrite and kept its header")
                    echo(proxy, "rewrite.test", "connect")
                    print("PASS CONNECT reached the rewritten echo service")
                for kind in ("socks", "udp"):
                    echo(proxy, "rewrite.test", kind)
                    print("PASS", protocol, kind, "reached the rewritten echo service")


def live_selection():
    with serve(Node(b"B")) as blue, serve(Node(b"G")) as green, chain("plain", "") as proxy:
        def rules(binding):
            return fixture("live_selection", BLUE_PORT=blue, GREEN_PORT=green, BINDING=binding)

        admin(proxy, "rules", {"name": "live", "content": rules("blue"), "enabled": True})
        wait_for(lambda: selected(proxy, "blue.test") == b"B", "blue node ready")
        wait_for(lambda: selected(proxy, "green.test") == b"G", "green node ready")
        assert selected(proxy, "switch.test") == b"B"
        # Both pools are already live. The first request after each acknowledged
        # save must see the new binding. No sleeps or retries between the two.
        for binding, marker in [("green", b"G"), ("blue", b"B")] * 3:
            admin(proxy, "rules/live", {"content": rules(binding)}, "PUT")
            observed = selected(proxy, "switch.test")
            assert observed == marker, (binding, marker, observed)
        print("PASS first SOCKS5 request used each of six published bindings")


def run():
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-listeners-") as tmp, ExitStack() as stack:
        root = Path(tmp)
        cert, pin = certificate(root)
        tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        tls.load_cert_chain(cert["certificate_path"], cert["key_path"])
        user, password = "fixture", secrets.token_hex(16)
        auth = b"Basic " + base64.b64encode(f"{user}:{password}".encode())
        ports, profiles = {}, {}
        for scheme in ("http", "https"):
            node = socketserver.ThreadingTCPServer((HOST, 0), ProfileProxy)
            node.name, node.auth = f"{scheme}.test".encode(), auth
            node.tls = tls if scheme == "https" else None
            port = stack.enter_context(serve(node))
            ports[scheme.upper() + "_PORT"] = port
            prefix = f"BIFROST_PROXY_{scheme.upper()}_"
            profiles[prefix + "ENDPOINT"] = f"{scheme}://{HOST}:{port}"
            profiles[prefix + "USERNAME"] = user
            profiles[prefix + "PASSWORD"] = password
        profiles["BIFROST_PROXY_HTTPS_PIN"] = "pin-sha256=" + pin
        origin = stack.enter_context(serve(ThreadingHTTPServer((HOST, 0), Origin)))
        source = root / "routes.txt"
        source.write_text(fixture("listener_routing", ORIGIN=origin, **ports))
        proxy, secure = free_port(), free_port()
        while secure == proxy:
            secure = free_port()
        stack.enter_context(bifrost(
            root, BIN, proxy, "--rules-file", str(source), "--proxy-user", f"{user}:{password}",
            "--app-intercept-include", "", "--app-intercept-exclude", "", HOME=tmp,
            BIFROST_HTTPS_LISTEN=f"{HOST}:{secure}", BIFROST_HTTPS_NAME=HOST, **profiles))
        admin(proxy, "proxy/address")
        for name in ("http.test", "https.test"):
            with connect(proxy, name, 443) as client:
                client.sendall(b"QRY")
                assert read_exact(client, 3) == b"ANS"
            print("PASS authenticated selection", name)
        with connect(proxy, "rewrite.test", 443) as client:
            client.sendall(b"GET /rewrite HTTP/1.1\r\nHost: rewrite.test\r\nConnection: close\r\n\r\n")
            assert b" 200 " in headers(client)
            assert read_exact(client, 8) == b"/rewrite"
        print("PASS SOCKS host rewrite takes precedence over the unused group")
        https_records(root, proxy, secure, origin, auth)
        temporary_port(root, proxy)


if __name__ == "__main__":
    run()
    effective_rewrites()
    live_selection()
