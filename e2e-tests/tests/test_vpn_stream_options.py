"""Prove default Trojan H2Mux reuse and native Shadowsocks HTTP framing."""
import base64
import json
import os
import secrets
import select
import socket
import socketserver
import subprocess
import tempfile
import threading
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path

from test_sing_box_encrypted import HOST, certificate, free_port, running
from test_vpn_local_inbounds import session
from test_vpn_tls_transport import round_trip


class Forward(socketserver.BaseRequestHandler):
    def handle(self):
        peer = self.request
        peer.settimeout(10)
        first = peer.recv(16384)
        if not first:
            return
        if self.server.obfs:
            while b"\r\n\r\n" not in first:
                chunk = peer.recv(16384)
                assert chunk and len(first) < 8192
                first += chunk
            header, first = first.split(b"\r\n\r\n", 1)
            request, *lines = header.split(b"\r\n")
            assert request == b"GET / HTTP/1.1"
            headers = dict(line.split(b": ", 1) for line in lines)
            assert headers[b"Host"] == f"{HOST}:{self.server.server_address[1]}".encode()
            assert headers[b"Upgrade"] == b"websocket" and int(headers[b"Content-Length"]) > 0
            assert len(base64.urlsafe_b64decode(headers[b"Sec-WebSocket-Key"])) == 16
            peer.sendall(b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n")
        self.server.sessions.append(self.client_address)
        with socket.create_connection((HOST, self.server.backend), 10) as upstream:
            upstream.sendall(first)
            while True:
                for side in select.select([upstream, peer], [], [], 10)[0]:
                    try:
                        data = side.recv(65536)
                        if not data:
                            return
                        (upstream if side is peer else peer).sendall(data)
                    except ConnectionError:
                        return


def test_framing():
    sing = str(Path(os.environ["SING_BOX_BIN"]).resolve())
    with tempfile.TemporaryDirectory() as tmp:
        root = Path(tmp)
        tls, _ = certificate(root)
        for name in ["mux", "ss-plugin"]:
            path = root / name
            path.mkdir()
            backend, public, local = (free_port() for _ in range(3))
            password = secrets.token_hex(16)
            if name == "mux":
                options = dict(type="trojan", multiplex=dict(enabled=True))
                servers = [dict(options, listen=HOST, listen_port=backend,
                                users=[dict(password=password)], tls=tls)]
                options.update(tls=dict(enabled=True, server_name=HOST,
                                        certificate=(root / "cert.pem").read_text()))
            else:
                options = dict(type="shadowsocks", method="aes-256-gcm")
                servers = [dict(options, network=network, listen=HOST, listen_port=p,
                                password=password) for network, p in [("tcp", backend), ("udp", public)]]
                options.update(plugin="obfs-local", plugin_opts="obfs=http")
            cfg = path / "server.json"
            cfg.write_text(json.dumps(dict(inbounds=servers, outbounds=[dict(type="direct")])))
            gateway = dict(options, tag="gateway", server=HOST, server_port=public, password=password)
            config = dict(inbounds=[dict(type="socks", listen=HOST, listen_port=local)],
                          outbounds=[gateway], route=dict(final="gateway"))
            profile = path / "profile.json"
            profile.write_text(json.dumps(config))
            subprocess.run([sing, "check", "-c", str(profile)], check=True, timeout=10)
            with running(path, [sing, "run", "-c", str(cfg)], backend), \
                    socketserver.ThreadingTCPServer((HOST, public), Forward) as server:
                server.daemon_threads = True
                server.sessions, server.backend, server.obfs = [], backend, name != "mux"
                worker = threading.Thread(target=server.serve_forever, daemon=True)
                worker.start()
                try:
                    with session(path, config):
                        # One TLS readiness probe, followed by one shared H2 connection.
                        with ThreadPoolExecutor(max_workers=4) as pool:
                            list(pool.map(round_trip, [local] * 4))
                        assert len(server.sessions) == (2 if name == "mux" else 4), server.sessions
                    print("PASS", name, "four concurrent TCP and UDP streams", flush=True)
                finally:
                    server.shutdown()
                    worker.join(2)


if __name__ == "__main__":
    test_framing()
