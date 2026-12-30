"""Run a real profile with loopback listeners and no OS adapter or proxy changes."""
import json
import os
import socket
import subprocess
import tempfile
import time
from contextlib import contextmanager
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path
from threading import Thread

from test_vpn_chains import BIN, HOST, free_port, run


@contextmanager
def session(root, config):
    src = root / "local.json"
    src.write_text(json.dumps(config))
    run(root, 8888, "vpn", "import", str(src))
    env = dict(os.environ, BIFROST_DATA_DIR=str(root / "data"), BIFROST_DISABLE_TRAY="1")
    proc = subprocess.Popen([BIN, "vpn", "connect", "local", "--mode", "profile"],
                            env=env, cwd=root)
    try:
        for _ in range(300):
            if (root / "data/vpn/session.json").exists() or proc.poll() is not None:
                break
            time.sleep(0.05)
        assert "loopback" in run(root, 8888, "vpn", "status")
        yield
        run(root, 8888, "vpn", "disconnect")
        assert proc.wait(10) == 0
    finally:
        if proc.poll() is None:
            proc.kill()
            proc.wait()


class Echo(BaseHTTPRequestHandler):
    def do_POST(self):
        assert not self.headers.get("Proxy-Authorization")
        data = self.rfile.read(int(self.headers["Content-Length"]))
        self.send_response(200)
        self.send_header("Content-Length", str(len(data)))
        self.end_headers()
        self.wfile.write(data)


def read(sock, size):
    data = bytearray()
    while len(data) < size:
        chunk = sock.recv(size - len(data))
        assert chunk, "unexpected EOF"
        data.extend(chunk)
    return bytes(data)


def socks(sock, cmd, port):
    sock.sendall(b"\x05\x01\x00")
    assert read(sock, 2) == b"\x05\x00"
    sock.sendall(bytes([5, cmd, 0, 1, 127, 0, 0, 1]) + port.to_bytes(2, "big"))
    reply = read(sock, 10)
    assert reply[:4] == b"\x05\x00\x00\x01", reply
    return int.from_bytes(reply[-2:], "big")


def test_listeners():
    ports = {}
    for kind in ("mixed", "socks", "http"):
        port = free_port()
        while port in ports.values():
            port = free_port()
        ports[kind] = port
    config = dict(inbounds=[dict(type=k, listen=HOST, listen_port=p) for k, p in ports.items()],
                  outbounds=[dict(type="direct", tag="direct")],
                  route=dict(rules=[dict(port=1, action="reject")]))
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer((HOST, 0), Echo) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        dest = f"{HOST}:{server.server_port}"
        body = os.urandom(70000)
        headers = (f" HTTP/1.1\r\nHost: {dest}\r\nConnection: close\r\n"
                   f"Content-Length: {len(body)}\r\n\r\n").encode()
        with session(Path(tmp), config):
            for kind, port in ports.items():
                if kind != "socks":
                    with socket.create_connection((HOST, port), 5) as s:
                        s.sendall(f"POST http://{dest}/".encode() + headers + body)
                        assert s.makefile("rb").read().endswith(body)
                    with socket.create_connection((HOST, port), 5) as s:
                        s.sendall(f"CONNECT {dest} HTTP/1.1\r\nHost: {dest}\r\n\r\n".encode()
                                  + b"POST /" + headers + body)
                        response = s.makefile("rb").read()
                        assert response.startswith(b"HTTP/1.1 200") and response.endswith(body)
                    with socket.create_connection((HOST, port), 5) as s:
                        s.sendall(b"CONNECT 127.0.0.1:1 HTTP/1.1\r\nHost: 127.0.0.1:1\r\n\r\n")
                        assert b"502" in s.makefile("rb").readline()
                if kind != "http":
                    with socket.create_connection((HOST, port), 5) as s:
                        socks(s, 1, server.server_port)
                        s.sendall(b"POST /" + headers + body)
                        assert s.makefile("rb").read().endswith(body)
                    with socket.create_connection((HOST, port), 5) as s, \
                            socket.socket(type=socket.SOCK_DGRAM) as sock:
                        sock.bind((HOST, 0))
                        sock.settimeout(4)
                        addr = sock.getsockname()[1]
                        relay = socks(s, 3, addr)
                        prefix = bytes([0, 0, 0, 1, 127, 0, 0, 1]) + addr.to_bytes(2, "big")
                        for _ in range(20):
                            payload = os.urandom(1024)
                            sock.sendto(prefix + payload, (HOST, relay))
                            data, sender = sock.recvfrom(2048)
                            assert data == payload
                            sock.sendto(data, sender)
                            assert sock.recvfrom(2048) == (prefix + payload, (HOST, relay))
        server.shutdown()
        for port in ports.values():
            with socket.socket() as s:
                assert s.connect_ex((HOST, port)) != 0


def test_credentials():
    with tempfile.TemporaryDirectory() as tmp, ThreadingHTTPServer((HOST, 0), Echo) as server:
        Thread(target=server.serve_forever, daemon=True).start()
        dest = f"{HOST}:{server.server_port}"
        port = free_port()
        conf = dict(inbounds=[dict(type="mixed", tag="auth", listen=HOST, listen_port=port,
                                   users=[dict(username="foo", password="bar")])],
                    outbounds=[dict(type="direct", tag="direct")],
                    route=dict(rules=[dict(inbound="auth", port=server.server_port, action="reject")]))
        with session(Path(tmp), conf):
            for token, status in [("", 407), ("Zm9vOmJhZA==", 407), ("Zm9vOmJhcg==", 502)]:
                with socket.create_connection((HOST, port), 5) as s:
                    auth = f"Proxy-Authorization: Basic {token}\r\n" if token else ""
                    s.sendall(f"CONNECT {dest} HTTP/1.1\r\nHost: {dest}\r\n{auth}\r\n".encode())
                    assert s.makefile("rb").readline().split()[1] == str(status).encode()
            for password, code in [(b"bad", 1), (b"bar", 0)]:
                with socket.create_connection((HOST, port), 5) as s:
                    s.sendall(b"\x05\x02\x00\x02")
                    assert read(s, 2) == b"\x05\x02"
                    s.sendall(b"\x01\x03foo\x03" + password)
                    assert read(s, 2) == bytes([1, code])
                    if not code:
                        s.sendall(bytes([5, 1, 0, 1, 127, 0, 0, 1]) + server.server_port.to_bytes(2, "big"))
                        assert read(s, 10)[1] == 4
        server.shutdown()


if __name__ == "__main__":
    test_listeners()
    test_credentials()
