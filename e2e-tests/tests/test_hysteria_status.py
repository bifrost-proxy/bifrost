"""Opt-in Hysteria 2 interoperability with the official client, all on loopback."""
import json
import os
import secrets
import select
import socket
import socketserver
import ssl
import sys
import subprocess
import tempfile
import time
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack, nullcontext
from pathlib import Path

from test_admin_https import credentials, strict_context
from test_network_policy import Dns, address, admin, connect, echo, headers, serve
from test_route_continuity import accept_websocket
from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, read_exact, running


def listener(stack, listen=True):
    server = stack.enter_context(socket.socket())
    server.bind((HOST, 0))
    if listen:
        server.listen()
    server.settimeout(5)
    return server


def wait_for_reply(port, dest_port):
    sock = socket.create_connection((HOST, port), timeout=5)
    try:
        sock.sendall(b"\x05\x01\x00")
        assert read_exact(sock, 2) == b"\x05\x00"
        sock.sendall(b"\x05\x01\x00" + address(HOST, dest_port))
        return sock
    except BaseException:
        sock.close()
        raise


def exchange(port, host, target, origin):
    # With fastOpen off the SOCKS reply requires a successful TCPResponse.
    start = time.monotonic()
    with connect(port, host, target) as client:
        elapsed = time.monotonic() - start
        with origin.accept()[0] as peer:
            peer.settimeout(4)
            peer.sendall(b"ready")
            assert read_exact(client, 5) == b"ready"
            client.sendall(b"first request")
            assert read_exact(peer, 13) == b"first request"
            peer.sendall(b"reply")
            assert read_exact(client, 5) == b"reply"
    print("PASS response before payload, server-first and echo", host, target, round(elapsed * 1000), "ms")


def check_inspected_websocket(api, port, origin):
    # The listener must pass its resolver to the regular WebSocket handler.
    dns = socketserver.ThreadingUDPServer((HOST, 0), Dns)
    dns.queries = []
    dns.nx = dns.dual = False
    target = origin.getsockname()[1]

    def reply():
        with origin.accept()[0] as peer:
            peer.settimeout(4)
            assert headers(peer).startswith(b"GET /socket HTTP/1.1")
            accept_websocket(peer)

    with serve(dns) as resolver, ThreadPoolExecutor(max_workers=1) as pool:
        admin(api, "rules", dict(name="socket_check", enabled=True,
                                 content=f"socket.test dns://{HOST}:{resolver}"))
        admin(api, "config/tls", dict(enable_tls_interception=True), method="PUT")
        try:
            done = pool.submit(reply)
            with connect(port, HOST, target) as sock:
                sock.sendall((f"GET /socket HTTP/1.1\r\nHost: socket.test:{target}\r\n"
                              "Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Version: 13\r\n"
                              "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").encode())
                assert b" 101 " in headers(sock)
                sock.sendall(b"\x81\x81abcd0")
                assert read_exact(sock, 3) == b"\x81\x01A"
            done.result(timeout=6)
            assert 1 in dns.queries
            print("PASS inspected WebSocket used the configured loopback DNS resolver")
        finally:
            admin(api, "config/tls", dict(enable_tls_interception=False), method="PUT")
            admin(api, "rules/socket_check", method="DELETE")


def check_pipelined(root, client, config, original, named, fixed, unavailable, api):
    # Fast Open supplies application bytes together with the IP destination.
    # Both HTTP Host and a normal TLS ClientHello must choose the named origin.
    credentials(root)
    client_tls = strict_context(root / "issuer.crt")
    server_tls = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
    server_tls.load_cert_chain(root / "chain.pem", root / "leaf.key")
    request = b"GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n"
    reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nOK"

    def respond(tls):
        with named.accept()[0] as peer:
            peer.settimeout(4)
            with (server_tls.wrap_socket(peer, server_side=True) if tls else nullcontext(peer)) as stream:
                assert headers(stream) == request
                stream.sendall(reply)

    port = free_port()
    profile = json.loads(config.read_text())
    profile.update(fastOpen=True, socks5=dict(listen=f"{HOST}:{port}"))
    fast = root / "pipelined.json"
    fast.write_text(json.dumps(profile))
    with running(root, [client, "client", "--disable-update-check", "-c", fast], port):
        check_inspected_websocket(api, port, original)
        # A matching name in an early request cannot displace a fixed IP
        # route or turn an unavailable IP selection into a working connection.
        with connect(port, HOST, 80) as sock:
            sock.sendall(request)
            with fixed.accept()[0] as peer:
                peer.settimeout(4)
                assert headers(peer) == request
                peer.sendall(reply)
                assert read_exact(sock, len(reply)) == reply
        assert not select.select([named], [], [], 0)[0]
        print("PASS explicit IP takes priority over early Host")
        with connect(port, HOST, unavailable.getsockname()[1]) as sock:
            sock.settimeout(3)
            try:
                sock.sendall(request)
                assert sock.recv(1) == b""
            except (ConnectionResetError, BrokenPipeError):
                pass
        assert not select.select([named, unavailable], [], [], 0)[0]
        print("PASS unavailable IP selection with early Host has no other exit")
        with ThreadPoolExecutor(max_workers=1) as pool:
            for tls in (False, True):
                done = pool.submit(respond, tls)
                with connect(port, HOST, original.getsockname()[1]) as sock:
                    with (client_tls.wrap_socket(sock, server_hostname="localhost") if tls else nullcontext(sock)) as stream:
                        stream.sendall(request)
                        assert read_exact(stream, len(reply)) == reply
                done.result(timeout=6)
                assert not select.select([original], [], [], 0)[0]
                print("PASS pipelined named route", "verified TLS SNI" if tls else "HTTP Host")


def run(root, binary, client):
    with ExitStack() as stack:
        fixed, named, slow, undecided = (listener(stack) for _ in range(4))
        refused = listener(stack, listen=False)
        fail_target, slow_target, unavailable = (listener(stack) for _ in range(3))
        wrong_exits = [fail_target, slow_target, unavailable]
        fixture = ROOT / "e2e-tests/rules/udp_tunnels/hysteria_status.txt"
        text = fixture.read_text()
        for key, origin in (
            ("FIXED", fixed), ("NAMED", named), ("REFUSED", refused), ("SLOW", slow),
            ("FAIL_TARGET", fail_target), ("SLOW_TARGET", slow_target), ("UNAVAILABLE", unavailable),
        ):
            text = text.replace(key + "_PORT", str(origin.getsockname()[1]))
        rules = root / "rules.txt"
        switches, marker, routes = text.partition("# Live routes")
        assert marker and routes.strip()
        rules.write_text(switches)
        secret = secrets.token_hex(20)
        ports = set()
        while len(ports) < 3:
            ports.add(free_port())
        api, hy, socks = ports
        stack.enter_context(bifrost(
            root, binary, api, "--rules-file", str(rules), HOME=str(root),
            BIFROST_HYSTERIA2_LISTEN=f"{HOST}:{hy}", BIFROST_HYSTERIA2_NAME=HOST,
            BIFROST_HYSTERIA2_USERS=json.dumps({"phone": secret}),
        ))
        def bind(target, revision):
            file = root / "device.json"
            file.write_text(json.dumps(dict(
                nodes=[], sets=[], groups=[], routes=[],
                bindings=[dict(protocol="hysteria2", user="phone", target=target)],
            )))
            output = subprocess.check_output(
                [binary, "-p", str(api), "policy", "publish", file, "--revision", str(revision)],
                cwd=root, env=dict(os.environ, BIFROST_DATA_DIR=str(root / "data")), timeout=10,
            )
            assert json.loads(output)["revision"] == revision + 1

        bind("auto", 0)
        ca = root / "data/hysteria2/ca.crt"
        config = root / "client.json"
        config.write_text(json.dumps(dict(
            server=f"{HOST}:{hy}", auth=secret, fastOpen=False,
            tls=dict(sni=HOST, ca=str(ca)), socks5=dict(listen=f"{HOST}:{socks}"),
        )))
        stack.enter_context(running(root, [client, "client", "--disable-update-check", "-c", config], socks))
        # A name cannot change a route in an empty book. Publish and remove
        # the routes on this same tunnel to check that this decision is live.
        exchange(socks, HOST, undecided.getsockname()[1], undecided)
        admin(api, "rules", dict(name="unrelated", content=f"other.test host://{HOST}:{named.getsockname()[1]}", enabled=True))
        exchange(socks, HOST, undecided.getsockname()[1], undecided)
        assert not select.select([named], [], [], 0)[0]
        print("PASS unrelated hostname rule preserves waiting IP client")
        admin(api, "rules/unrelated", method="DELETE")
        admin(api, "rules", dict(name="hy_status", content=routes, enabled=True))
        exchange(socks, HOST, 80, fixed)
        exchange(socks, "localhost", 443, named)
        # The upstream port is bound but not listening. The official client
        # maps a Hysteria dial error to SOCKS Host Unreachable.
        with wait_for_reply(socks, fail_target.getsockname()[1]) as sock:
            # macOS can silently drop connects to a bound, non-listening
            # port. Allow the relay's 10 s dial timeout to return its status.
            if sys.platform == "darwin":
                sock.settimeout(15)
            assert read_exact(sock, 2) == b"\x05\x04"
        print("PASS failed dial reported to the waiting client")
        with wait_for_reply(socks, unavailable.getsockname()[1]) as sock:
            assert read_exact(sock, 2) == b"\x05\x04"
        assert not select.select(wrong_exits, [], [], 0)[0]
        print("PASS failed dial and unavailable selection have no direct fallback")
        # The same name works in TCPRequest and early data. Once the client
        # has waited for a successful IP dial, later bytes stay on that stream.
        request = b"GET / HTTP/1.1\r\nHost: localhost\r\n\r\n"
        with connect(socks, HOST, undecided.getsockname()[1]) as sock, undecided.accept()[0] as peer:
            peer.settimeout(4)
            sock.sendall(request)
            assert headers(peer) == request
            peer.sendall(b"ok")
            assert read_exact(sock, 2) == b"ok"
        assert not select.select([named], [], [], 0)[0]
        print("PASS Host after TCPResponse stays on the original IP route")
        slow_port = slow_target.getsockname()[1]
        with wait_for_reply(socks, slow_port) as sock, slow.accept()[0] as upstream:
            upstream.settimeout(3)
            assert headers(upstream).startswith(f"CONNECT {HOST}:{slow_port} ".encode())
            assert not select.select([sock], [], [], 0.1)[0]
            sock.settimeout(15)
            assert read_exact(sock, 2) == b"\x05\x04"
            assert upstream.recv(1) == b""
        print("PASS upstream timeout returned failure and released the connection")
        with wait_for_reply(socks, slow_port) as sock, slow.accept()[0] as upstream:
            upstream.settimeout(3)
            assert headers(upstream).startswith(f"CONNECT {HOST}:{slow_port} ".encode())
            assert not select.select([sock], [], [], 0.1)[0]
            upstream.sendall(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            success = read_exact(sock, 4)
            assert success[:3] == b"\x05\x00\x00" and success[3] in (1, 4)
            read_exact(sock, 6 if success[3] == 1 else 18)
            sock.sendall(b"ok")
            assert read_exact(upstream, 2) == b"ok"
            upstream.sendall(b"reply")
            assert read_exact(sock, 5) == b"reply"
        print("PASS upstream CONNECT completed before the client received success")
        exchange(socks, HOST, 80, fixed)
        check_pipelined(root, client, config, undecided, named, fixed, unavailable, api)
        assert not select.select(wrong_exits + [named, undecided], [], [], 0)[0]
        print("PASS no traffic to unselected destinations")
        # A device with an explicit direct exit supersedes an ordinary
        # missing selection. Removing the binding restores the refusal.
        bind("direct", 1)
        exchange(socks, HOST, unavailable.getsockname()[1], unavailable)
        bind("auto", 2)
        with wait_for_reply(socks, unavailable.getsockname()[1]) as sock:
            assert read_exact(sock, 2) == b"\x05\x04"
        assert not select.select(wrong_exits, [], [], 0)[0]
        print("PASS device exit owns its route and selection refusal returns after withdrawal")
        admin(api, "rules/hy_status", method="DELETE")
        exchange(socks, HOST, undecided.getsockname()[1], undecided)
        echo(socks, HOST, "udp")
        print("PASS TCP and UDP after failed streams")
        bind("deny", 3)
        with wait_for_reply(socks, undecided.getsockname()[1]) as sock:
            assert read_exact(sock, 2) == b"\x05\x04"
        assert not select.select([undecided], [], [], 0)[0]
        bind("auto", 4)
        exchange(socks, HOST, undecided.getsockname()[1], undecided)
        print("PASS live device refusal and empty automatic policy")


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O so validation is enabled")
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-hysteria-", dir=ROOT) as tmp:
        run(Path(tmp), Path(os.environ["BIFROST_BIN"]).resolve(), Path(os.environ["HYSTERIA_BIN"]).resolve())
