"""Authenticated loopback VPN fixtures. No external DNS, client or account."""
import base64
import hashlib
from http.client import HTTPConnection
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from threading import Thread
import json
import os
from pathlib import Path
import secrets
import socket
import sqlite3
import ssl
import subprocess
import tempfile
import time
from urllib.request import build_opener, ProxyHandler, Request

from test_sing_box_encrypted import HOST, ROOT, bifrost, free_port, read_exact

BIN = Path(os.environ.get("BIFROST_BIN", ROOT / "target/debug/bifrost")).resolve()


def exercise_streams(admin, api):
    event = b"data: private-event\n\n"
    frame = b"private-frame"

    class Handler(BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def do_POST(self):
            data = self.rfile.read(int(self.headers["Content-Length"]))
            time.sleep(0.03)
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            if self.path == "/events":
                self.send_response(200)
                self.send_header("Content-Type", "text/event-stream")
                self.send_header("Connection", "close")
                self.end_headers()
                self.wfile.write(event)
                self.close_connection = True
                return
            key = self.headers["Sec-WebSocket-Key"]
            accept = hashlib.sha1((key + "258EAFA5-E914-47DA-95CA-C5AB0DC85B11").encode()).digest()
            self.send_response(101)
            self.send_header("Connection", "Upgrade")
            self.send_header("Upgrade", "websocket")
            self.send_header("Sec-WebSocket-Accept", base64.b64encode(accept).decode())
            self.end_headers()
            self.wfile.write(bytes([0x81, len(frame)]) + frame)
            self.close_connection = True

        def log_message(self, *_):
            pass

    with ThreadingHTTPServer((HOST, 0), Handler) as origin:
        Thread(target=origin.serve_forever, daemon=True).start()
        host = f"{HOST}:{origin.server_port}"
        try:
            conn = HTTPConnection(HOST, admin, timeout=5)
            body = b"private-post" * 4096
            conn.request("POST", f"http://{host}/echo", body, headers={"Host": host})
            response = conn.getresponse()
            assert response.status == 200 and response.read() == body
            conn.request("GET", f"http://{host}/events", headers={"Host": host})
            response = conn.getresponse()
            assert response.status == 200 and response.read() == event
            conn.close()
            with socket.create_connection((HOST, admin), 5) as stream:
                stream.sendall((f"GET http://{host}/ws HTTP/1.1\r\nHost: {host}\r\n"
                                "Connection: Upgrade\r\nUpgrade: websocket\r\n"
                                "Sec-WebSocket-Version: 13\r\n"
                                "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\n\r\n").encode())
                with stream.makefile("rb") as reader:
                    status = reader.readline()
                    assert b"101" in status, status
                    while reader.readline().strip():
                        pass
                    assert reader.read(2 + len(frame)) == bytes([0x81, len(frame)]) + frame
        finally:
            origin.shutdown()
    rows = api("traffic?limit=10")["records"]
    assert len(rows) == 3, rows
    for r in rows:
        detail = api("traffic/" + r["id"])
        assert not detail.get("response_body_ref") and not detail.get("request_body_ref")
        if detail["method"] == "POST":
            assert detail["upload_bytes"] == detail["download_bytes"] == len(body)
            assert detail["duration_ms"] >= 25 and detail.get("timing")
            continue
        frames = api("traffic/" + r["id"] + "/frames")
        assert not frames["frames"], frames
    totals = api()["total"]
    assert totals["requests"] == 3 and totals["upload_bytes"] == len(body), totals
    assert totals["download_bytes"] == len(body) + len(event) + len(frame), totals
    print("PASS SSE and WebSocket delivery without caching or duplicate bytes", flush=True)


def exercise_failure(admin, api):
    # The upstream consumes the request and drops the connection before headers.
    with socket.socket() as closed:
        closed.bind((HOST, 0))
        closed.listen(3)
        closed.settimeout(5)
        def drop_response():
            try:
                while True:
                    with closed.accept()[0] as client:
                        client.settimeout(2)
                        client.recv(4096)
            except OSError:
                pass
        Thread(target=drop_response, daemon=True).start()
        host = f"{HOST}:{closed.getsockname()[1]}"
        conn = HTTPConnection(HOST, admin, timeout=6)
        conn.request("GET", f"http://{host}/offline", headers={"Host": host})
        response = conn.getresponse()
        assert response.status == 502, response.status
        response.read()
        conn.close()
    matches = api("traffic/query", "POST", {"url_contains": "/offline"})["records"]
    assert len(matches) == 1
    detail = api("traffic/" + matches[0]["id"])
    assert detail["status"] == 502 and detail["error_message"]
    assert not detail.get("response_body_ref")
    assert api()["total"]["requests"] == 4
    print("PASS failed request counted with status and error", flush=True)


def exercise(root):
    admin, listener = free_port(), free_port()
    users = {name: secrets.token_hex(24) for name in ("alice", "bob", "guest")}
    client = build_opener(ProxyHandler({}))

    def api(path="metrics/usage", method="GET", data=None):
        url = f"http://{HOST}:{admin}/_bifrost/api/{path}"
        req = Request(url, method=method, headers={"Content-Type": "application/json"},
                      data=json.dumps(data).encode() if data is not None else None)
        with client.open(req, timeout=6) as res:
            return json.load(res)

    def connect(user, cmd, dst):
        sock = tls.wrap_socket(socket.create_connection((HOST, listener), 5), server_hostname=HOST)
        auth = hashlib.sha224(users[user].encode()).hexdigest().encode()
        sock.sendall(auth + b"\r\n" + bytes([cmd]) + dst + b"\r\n")
        return sock

    env = dict(BIFROST_TROJAN_LISTEN=f"{HOST}:{listener}", BIFROST_TROJAN_NAME=HOST,
               BIFROST_TROJAN_USERS=json.dumps(users))
    with bifrost(root, BIN, admin, "--super-performance-mode", **env):
        policy = root / "policy.json"
        policy.write_text(json.dumps(dict(nodes=[], sets=[], groups=[], routes=[], bindings=[
            dict(protocol="trojan", user="alice", device="phone", target="direct"),
            dict(protocol="trojan", user="bob", device="tablet", target="direct"),
        ])))
        subprocess.run([BIN, "-p", str(admin), "policy", "publish", policy, "--revision", "0"],
                       check=True, capture_output=True, timeout=15,
                       env=dict(os.environ, BIFROST_DATA_DIR=str(root / "data")))
        tls = ssl.create_default_context(cafile=str(root / "data/trojan/ca.crt"))
        with socket.socket() as origin:
            origin.bind((HOST, 0))
            origin.listen()
            origin.settimeout(8)
            addr = b"\x03\x09localhost" + origin.getsockname()[1].to_bytes(2, "big")
            for i, user in enumerate(("alice", "bob"), 1):
                with connect(user, 1, addr) as stream:
                    upload = b"u" * (8192*i)
                    download = b"r" * (16384*i)
                    stream.sendall(upload)
                    with origin.accept()[0] as server:
                        server.settimeout(5)
                        assert read_exact(server, len(upload)) == upload
                        deadline = time.monotonic() + 5
                        while True:
                            rows = api(f"traffic?account_name={user}")["records"]
                            if len(rows) == 1 and rows[0]["up"] == len(upload):
                                assert rows[0]["down"] == 0 and rows[0]["ss"]["is_open"]
                                break
                            assert time.monotonic() < deadline, "No live upload before response"
                            time.sleep(.05)
                        server.sendall(download)
                        assert read_exact(stream, len(download)) == download
                        snapshot = api()
                        assert snapshot["total"]["flows"] == i, snapshot
                        assert snapshot["total"]["download_bps"] > 0
                        assert snapshot["total"]["upload_bps"] > 0
        with socket.socket(type=socket.SOCK_DGRAM) as origin:
            origin.bind((HOST, 0))
            origin.settimeout(5)
            addr = b"\x01" + socket.inet_aton(HOST) + origin.getsockname()[1].to_bytes(2, "big")
            with connect("guest", 3, addr) as stream:
                for _ in range(2):
                    stream.sendall(addr + b"\x00\x04\r\nping")
                    data, peer = origin.recvfrom(4096)
                    assert data == b"ping"
                    origin.sendto(b"pong!", peer)
                    assert read_exact(stream, 16) == addr + b"\x00\x05\r\npong!"
        snap = api()
        def totals(key):
            return {r["name"]: (r["flows"], r["upload_bytes"], r["download_bytes"]) for r in snap[key]}
        a, b, c = (1, 8192, 16384), (1, 16384, 32768), (1, 8, 10)
        assert totals("accounts") == {"trojan/alice": a, "trojan/bob": b, "trojan/guest": c}, snap
        assert totals("devices") == {"phone": a, "tablet": b, None: c}, snap
        assert totals("hosts") == {"localhost": (2, 24576, 49152), HOST: c}, snap
        assert totals("client_ips") == {HOST: (3, 24584, 49162)}, snap
        assert snap["total"]["requests"] == 0
        deadline = time.monotonic() + 5
        while True:
            rows = api("traffic?limit=20")["records"]
            if len(rows) == 3 and all(not r["ss"]["is_open"] for r in rows):
                break
            assert time.monotonic() < deadline, "VPN connections did not close"
            time.sleep(.05)
        assert {r["acct"]: (r["proto"], r["vpn"]["device_name"], r["up"], r["down"]) for r in rows} == {
            "alice": ("TCP", "phone", 8192, 16384),
            "bob": ("TCP", "tablet", 16384, 32768),
            "guest": ("UDP", None, 8, 10),
        }
        assert all(r["cip"] == HOST and r["lp"] == listener for r in rows)
        assert len(api("traffic?device_name_empty=true")["records"]) == 1
        print("PASS two TCP accounts and one UDP association, shared IP, exact bytes, live rates", flush=True)
        time.sleep(snap["window_seconds"] + .2)
        idle = api()
        for r in [idle["total"]] + sum((idle[k] for k in ("accounts","devices","hosts","client_ips")), []):
            assert r["upload_bps"] == r["download_bps"] == 0
        assert idle["total"]["download_bytes"] == 49162
        # A tunnel can outlive the observation window. Continue on the same
        # association after clearing and make sure no old bytes are replayed.
        with socket.socket(type=socket.SOCK_DGRAM) as origin:
            origin.bind((HOST, 0))
            origin.settimeout(5)
            addr = b"\x01" + socket.inet_aton(HOST) + origin.getsockname()[1].to_bytes(2, "big")
            with connect("guest", 3, addr) as stream:
                # One association, two concurrent destinations. Repeated packets
                # to the first one must not inflate its peer's counters.
                with socket.socket(type=socket.SOCK_DGRAM) as other:
                    other.bind((HOST, 0))
                    other.settimeout(5)
                    second = addr[:-2] + other.getsockname()[1].to_bytes(2, "big")
                    stream.sendall(second + b"\x00\x03\r\nfoo")
                    data, peer = other.recvfrom(4096)
                    assert data == b"foo"
                    other.sendto(b"bar", peer)
                    assert read_exact(stream, 14) == second + b"\x00\x03\r\nbar"
                for i in range(2):
                    stream.sendall(addr + b"\x00\x04\r\nping")
                    data, peer = origin.recvfrom(4096)
                    assert data == b"ping"
                    origin.sendto(b"pong!", peer)
                    assert read_exact(stream, 16) == addr + b"\x00\x05\r\npong!"
                    if i == 0:
                        deadline = time.monotonic() + 5
                        while True:
                            flows = api("traffic?account_name=guest")["records"]
                            live = {(r["vpn"]["target_port"], r["up"], r["down"])
                                    for r in flows if r["ss"]["is_open"]}
                            if live == {(int.from_bytes(second[-2:], "big"), 3, 3),
                                        (origin.getsockname()[1], 4, 5)}:
                                break
                            assert time.monotonic() < deadline, live
                            time.sleep(.05)
                        api("traffic", "DELETE")
                        assert api()["total"]["flows"] == 0
                snap = api()
                assert totals("accounts") == {"trojan/guest": (0, 4, 5)}, snap
                assert totals("devices") == {None: (0, 4, 5)}
        time.sleep(.35)
        assert not api("traffic?limit=10")["records"]
        api("traffic", "DELETE")
        print("PASS idle rates and post-clear bytes on a live UDP association", flush=True)
        def change(action, **kwargs):
            path = "policy/devices"
            return api(path, "POST", dict(action=action, revision=api(path)["revision"], **kwargs))

        result = change("create", protocol="trojan", name="Issued phone", target="direct")
        uid = next(r["id"] for r in result["rows"] if r["managed"])
        cfg = change("export", id=uid, host=HOST)["config"]
        users[uid] = next(o["password"] for o in cfg["outbounds"] if o["tag"] == "gateway")
        with socket.socket() as origin:
            origin.bind((HOST, 0))
            origin.listen()
            origin.settimeout(5)
            addr = b"\x01" + socket.inet_aton(HOST) + origin.getsockname()[1].to_bytes(2, "big")
            with connect(uid, 1, addr) as stream:
                stream.sendall(b"test")
                with origin.accept()[0] as server:
                    server.settimeout(5)
                    assert read_exact(server, 4) == b"test"
                    server.sendall(b"reply")
                    assert read_exact(stream, 5) == b"reply"
                    snap = api()
                    assert totals("accounts") == {"trojan/" + uid: (1, 4, 5)}
                    assert totals("devices") == {"Issued phone": (1, 4, 5)}
                    assert users[uid] not in json.dumps(snap)
                    change("enable", id=uid, enabled=False)
                    try:
                        assert not server.recv(1)
                    except ConnectionResetError:
                        pass
        change("delete", id=uid)
        print("PASS live issued device label, exact bytes and connection revocation", flush=True)
        api("traffic", "DELETE")
        exercise_streams(admin, api)
        exercise_failure(admin, api)
        files = list(root.rglob("traffic.db"))
        assert files
        for f in files:
            with sqlite3.connect(f.as_uri() + "?mode=ro", uri=True) as db:
                for table in ("traffic_records", "traffic_record_details"):
                    assert not db.execute("SELECT 1 FROM " + table).fetchone()
        print("PASS no persistent traffic records or details", flush=True)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-usage-", dir=ROOT) as d:
        exercise(Path(d))
