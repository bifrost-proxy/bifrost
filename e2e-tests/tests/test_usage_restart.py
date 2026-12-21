"""Two independent proxy hops. Verify the on-disk contract through real restarts."""
from contextlib import ExitStack
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import ssl
import subprocess
import tempfile
from threading import Thread
import time
from urllib.request import ProxyHandler, Request, build_opener

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, read_exact

BIN = Path(os.environ.get("BIFROST_BIN", ROOT / "target/debug/bifrost")).resolve()
CLIENT = build_opener(ProxyHandler({}))
BODY = b"secret-body-marker" * 1024
COUNTS = ("requests", "flows", "upload_bytes", "download_bytes")


class Echo(BaseHTTPRequestHandler):
    def do_POST(self):
        assert self.rfile.read(int(self.headers["Content-Length"])) == BODY
        self.send_response(200)
        self.send_header("Content-Length", str(len(BODY)))
        self.end_headers()
        self.wfile.write(BODY)

    def log_message(self, *_):
        pass


def api(port, path="metrics/usage", method="GET"):
    req = Request(f"http://{HOST}:{port}/_bifrost/api/{path}", method=method)
    with CLIENT.open(req, timeout=6) as response:
        return json.load(response)


def verify(port, idle=False):
    snap = api(port)
    t = snap["total"]
    m = api(port, "metrics")
    overview = api(port, "system/overview")["metrics"]
    for source in (m, overview):
        fields = ("total_requests", "total_flows", "bytes_sent", "bytes_received")
        assert [source[k] for k in fields] == [t[k] for k in COUNTS], (source, t)
        assert source["total_traffic_bytes"] == t["upload_bytes"] + t["download_bytes"]
    for group in ("accounts", "devices", "hosts", "client_ips"):
        for field in COUNTS:
            assert sum(row[field] for row in snap[group]) == t[field], group
        snap[group].sort(key=lambda r: str(r["name"]))
    for row in [t, *(r for g in ("accounts", "devices", "hosts", "client_ips") for r in snap[g])]:
        for key in ("upload_bps", "download_bps"):
            speed = row.pop(key)
            if idle:
                assert speed == 0
    if idle:
        assert m["bytes_sent_rate"] == m["bytes_received_rate"] == 0
        assert not api(port, "traffic?limit=10")["records"]
    return snap


def check_disk(root):
    path = root / "data/usage-v1.json"
    saved = json.loads(path.read_text())
    if os.name == "posix":
        assert not path.stat().st_mode & 0o077
    assert set(saved) == {"total", "accounts", "devices", "hosts", "client_ips"}
    assert set(saved["total"]) == set(COUNTS)
    for group in ("accounts", "devices", "hosts", "client_ips"):
        rows = saved[group]
        assert set(rows) == {"keys", "unknown", "overflow"}
        for counts in [*rows["keys"].values(), rows["unknown"], rows["overflow"]]:
            assert set(counts) == set(COUNTS)
    databases = list(root.rglob("traffic.db"))
    assert databases
    for file in databases:
        with sqlite3.connect(file.as_uri() + "?mode=ro", uri=True) as db:
            for table in ("traffic_records", "traffic_record_details"):
                assert not db.execute("SELECT 1 FROM " + table).fetchone()
    for file in (root / "data").rglob("*"):
        if file.is_file():
            data = file.read_bytes()
            for marker in (b"secret-body-marker", b"secret-header-marker", b"secret-path-marker"):
                assert marker not in data, file
    return saved["total"]


def abrupt_restart(base):
    root = base / "forced-stop"
    root.mkdir()
    port = free_port()
    env = {k: v for k, v in os.environ.items() if not k.startswith("BIFROST_")}
    env.update(BIFROST_DATA_DIR=str(root / "data"), BIFROST_DISABLE_TRAY="1",
               BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
               BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
               BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1")
    cmd = [BIN, "start", "--port", str(port), "--host", HOST, "--access-mode", "local_only",
           "--no-system-proxy", "--no-intercept", "--skip-cert-check"]
    with subprocess.Popen(cmd, cwd=root, env=env, stdout=subprocess.DEVNULL,
                          stderr=subprocess.DEVNULL) as proc:
        try:
            deadline = time.monotonic() + 20
            while True:
                assert proc.poll() is None and time.monotonic() < deadline
                try:
                    api(port)
                    break
                except OSError:
                    time.sleep(.1)
            with ThreadingHTTPServer((HOST, 0), Echo) as origin:
                Thread(target=origin.serve_forever, daemon=True).start()
                host = f"{HOST}:{origin.server_port}"
                client = HTTPConnection(HOST, port, timeout=5)
                client.request("POST", f"http://{host}/echo", BODY, {"Host": host})
                assert client.getresponse().read() == BODY
                client.close()
                origin.shutdown()
            path = root / "data/usage-v1.json"
            while not path.exists() or json.loads(path.read_text())["total"]["download_bytes"] != len(BODY):
                assert time.monotonic() < deadline
                time.sleep(.1)
            before = verify(port)
            assert before["total"]["requests"] == 1
        finally:
            proc.kill()
            proc.wait(timeout=5)
    with bifrost(root, BIN, port):
        assert verify(port) == before
        assert api(port)["total"]["download_bps"] == 0
        print("PASS forced stop in normal mode, no duplicate SQLite replay")


def exercise(base):
    a, b, listener = free_port(), free_port(), free_port()
    password = secrets.token_hex(24)
    env = dict(BIFROST_TROJAN_LISTEN=f"{HOST}:{listener}", BIFROST_TROJAN_NAME=HOST,
               BIFROST_TROJAN_USERS=json.dumps({"tester": password}))
    roots = {a: base / "ingress", b: base / "exit"}
    for root in roots.values():
        root.mkdir()

    def start(stack):
        for port, root in roots.items():
            stack.enter_context(bifrost(root, BIN, port, "--super-performance-mode",
                                         **(env if port == a else {})))

    def transfer():
        tls = ssl.create_default_context(cafile=str(roots[a] / "data/trojan/ca.crt"))
        auth = hashlib.sha224(password.encode()).hexdigest().encode() + b"\r\n"
        addr = b"\x01" + socket.inet_aton(HOST)
        with ThreadingHTTPServer((HOST, 0), Echo) as origin:
            Thread(target=origin.serve_forever, daemon=True).start()
            host = f"{HOST}:{origin.server_port}"
            request = (f"POST http://{host}/secret-path-marker HTTP/1.1\r\nHost: {host}\r\n"
                       f"Content-Length: {len(BODY)}\r\nX-Test: secret-header-marker\r\n"
                       "Connection: close\r\n\r\n").encode() + BODY
            with tls.wrap_socket(socket.create_connection((HOST, listener), 5), server_hostname=HOST) as s:
                s.sendall(auth + b"\x01" + addr + b.to_bytes(2, "big") + b"\r\n" + request)
                with s.makefile("rb") as reader:
                    headers = reader.readline()
                    assert b" 200 " in headers
                    while not headers.endswith(b"\r\n\r\n"):
                        line = reader.readline()
                        assert line
                        headers += line
                    assert reader.read(len(BODY)) == BODY
            origin.shutdown()
        with socket.socket(type=socket.SOCK_DGRAM) as udp:
            udp.bind((HOST, 0))
            udp.settimeout(5)
            dst = addr + udp.getsockname()[1].to_bytes(2, "big")
            with tls.wrap_socket(socket.create_connection((HOST, listener), 5), server_hostname=HOST) as s:
                s.sendall(auth + b"\x03" + dst + b"\r\n" + dst + b"\x00\x04\r\nping")
                msg, peer = udp.recvfrom(16)
                assert msg == b"ping"
                udp.sendto(b"pong!", peer)
                assert read_exact(s, 16) == dst + b"\x00\x05\r\npong!"
        return len(request) + 4, len(headers) + len(BODY) + 5

    with ExitStack() as stack:
        start(stack)
        up, down = transfer()
        saved = {p: verify(p) for p in roots}
        assert list(saved[a]["total"][k] for k in COUNTS) == [0, 2, up, down], saved[a]
        assert list(saved[b]["total"][k] for k in COUNTS) == [1, 0, len(BODY), len(BODY)]
        for port in roots:
            m = api(port, "metrics")
            t = saved[port]["total"]
            assert m["bytes_sent_rate"] == t["upload_bytes"] // 3 > 0
            assert m["bytes_received_rate"] == t["download_bytes"] // 3 > 0
        print("PASS VPN TCP/UDP → HTTP", saved[a]["total"], saved[b]["total"], flush=True)
    for port, root in roots.items():
        assert check_disk(root) == saved[port]["total"]
    with ExitStack() as stack:
        start(stack)
        for port in roots:
            assert verify(port, idle=True) == saved[port]
        print("PASS two restarts, four dimensions, zero rates and no retained detail", flush=True)
        up, down = transfer()
        assert verify(a)["total"]["upload_bytes"] == saved[a]["total"]["upload_bytes"] + up
        assert verify(b)["total"]["download_bytes"] == 2 * len(BODY)
        time.sleep(6)
        for port, root in roots.items():
            assert check_disk(root) == verify(port)["total"]
            api(port, "traffic", "DELETE")
            assert not any(verify(port, idle=True)["total"].values())
            assert not any(check_disk(root).values())
    with ExitStack() as stack:
        start(stack)
        for port in roots:
            assert not any(verify(port, idle=True)["total"].values())
        print("PASS clean resume, periodic checkpoint and durable full clear")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-restart-", dir=ROOT) as directory:
        exercise(Path(directory))
        abrupt_restart(Path(directory))
