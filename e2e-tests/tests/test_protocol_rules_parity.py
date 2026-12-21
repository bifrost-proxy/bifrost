#!/usr/bin/env python3
"""End-to-end 8-protocol x full-rules parity test (HTTP/SOCKS5/HTTPS/SS/Trojan/HY2/TUIC/WG).

Requires BIFROST_BIN, SING_BOX_BIN, h2, and aioquic in the Python environment.
Uses isolated temp directories and ephemeral ports only (never port 9900).
"""
import asyncio
import contextlib
import http.client
import http.server
import json
import os
import select
import socket
import ssl
import subprocess
import tempfile
import threading
import time
from pathlib import Path

from aioquic.asyncio import QuicConnectionProtocol, connect
from aioquic.h3.connection import H3_ALPN, H3Connection
from aioquic.h3.events import DataReceived, HeadersReceived
from aioquic.quic.configuration import QuicConfiguration
from h2.connection import H2Connection
from h2.events import (
    DataReceived as H2Data,
    ResponseReceived,
    StreamEnded,
    StreamReset,
)
from test_sing_box_encrypted import HOST, ROOT, free_port, read_exact, running

VPN_NAME = "vpn.test"
PASS_NAME = "pass.test"
HTTPS_OFF_NAME = "https-off.test"
RELAY_NAME = "relay.test"
OFF_NAME = "plain-off.test"
DEST_IP = "192.0.2.33"
DEST_BYTES = b"\x01" + socket.inet_aton(DEST_IP)
PAYLOAD = b"hello-inspection"
VPN_PROTOS = ["ss", "trojan", "hysteria2", "tuic", "wireguard"]
ALL_PROTOS = ["http_proxy", "socks5", "https_proxy", *VPN_PROTOS]


class OriginHandler(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        if self.path == "/raw":
            body = b"original-origin-body"
        elif self.path == "/pass":
            body = b"origin-tls-passthrough-ok"
        else:
            body = b"origin-passthrough"
        self.send_response(200)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def do_POST(self):
        length = int(self.headers.get("Content-Length", 0))
        payload = self.rfile.read(length)
        ok = self.headers.get("X-Test-In") == "yes" and payload == b"hello-server"
        self.send_response(200 if ok else 400)
        self.send_header("Content-Type", "text/plain")
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def log_message(self, *args):
        pass


def make_self_signed_cert(folder: Path, cn: str):
    cert = folder / f"{cn}.crt"
    key = folder / f"{cn}.key"
    subprocess.run(
        [
            "openssl", "req", "-x509", "-newkey", "rsa:2048", "-nodes",
            "-keyout", str(key), "-out", str(cert), "-days", "2",
            "-subj", f"/CN={cn}",
            "-addext", f"subjectAltName=DNS:{cn},DNS:{HTTPS_OFF_NAME},IP:127.0.0.1",
        ],
        check=True,
        stdout=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
    )
    return cert, key


def api(port, path, data=None, code=200):
    headers = {}
    if data is not None:
        headers["X-Bifrost-CSRF"] = api(port, "/security/csrf")["csrf_token"]
        headers["Content-Type"] = "application/json"
    conn = http.client.HTTPConnection(HOST, port, timeout=8)
    try:
        conn.request(
            "GET" if data is None else "PUT",
            "/_bifrost/api" + path,
            None if data is None else json.dumps(data),
            headers,
        )
        resp = conn.getresponse()
        body = resp.read()
        assert resp.status == code, (path, resp.status, resp.reason, body[:300])
        return json.loads(body)
    finally:
        conn.close()


def sb_settings(proto, ports, data):
    keys = json.loads((data / "vpn/credentials.json").read_text())
    port = ports[proto + "_port"]
    opts = dict(server=HOST, server_port=port)
    if proto == "wireguard":
        return dict(
            address=["10.31.0.2/32"],
            mtu=1280,
            private_key=keys["client_private_key"],
            peers=[
                dict(
                    address=HOST,
                    port=port,
                    public_key=keys["wireguard_public_key"],
                    allowed_ips=["0.0.0.0/0"],
                )
            ],
        )
    if proto == "ss":
        method = "2022-blake3-aes-256-gcm" if ":" in keys["ss_password"] else "aes-256-gcm"
        return dict(**opts, password=keys["ss_password"], method=method)
    opts["tls"] = dict(enabled=True, server_name=HOST, certificate_path=str(data / proto / "ca.crt"))
    if proto == "tuic":
        opts["uuid"], opts["password"] = next(iter(keys["tuic_users"].items()))
    else:
        opts["password"] = keys[proto + "_password"]
    if proto != "trojan":
        opts["tls"]["alpn"] = ["h3"]
    return opts


@contextlib.contextmanager
def sb_client(folder, sing_box_bin, proto, ports):
    port = free_port()
    key = "endpoints" if proto == "wireguard" else "outbounds"
    cfg = {
        "inbounds": [{"type": "socks", "listen": HOST, "listen_port": port}],
        key: [dict(type={"ss": "shadowsocks"}.get(proto, proto), tag="test", **sb_settings(proto, ports, folder / "data"))],
        "route": {"final": "test"},
    }
    config = folder / f"client-{proto}.json"
    config.write_text(json.dumps(cfg))
    with running(folder, [str(sing_box_bin), "run", "-c", str(config)], port):
        yield port


@contextlib.contextmanager
def open_socks_tcp(socks_port, target_host, target_port):
    with socket.create_connection((HOST, socks_port), timeout=8) as sock:
        sock.sendall(b"\x05\x01\x00")
        assert read_exact(sock, 2) == b"\x05\x00"
        if target_host == DEST_IP:
            addr = DEST_BYTES
        else:
            hb = target_host.encode()
            addr = b"\x03" + bytes([len(hb)]) + hb
        sock.sendall(b"\x05\x01\x00" + addr + target_port.to_bytes(2, "big"))
        hdr = read_exact(sock, 4)
        assert hdr[:2] == b"\x05\x00", f"SOCKS5 reply={hdr!r}"
        atyp = hdr[3]
        if atyp == 1:
            read_exact(sock, 6)
        elif atyp == 3:
            ln = read_exact(sock, 1)[0]
            read_exact(sock, ln + 2)
        elif atyp == 4:
            read_exact(sock, 18)
        yield sock


@contextlib.contextmanager
def open_socks_udp(socks_port):
    with socket.create_connection((HOST, socks_port), timeout=8) as sock:
        sock.sendall(b"\x05\x01\x00")
        assert read_exact(sock, 2) == b"\x05\x00"
        sock.sendall(b"\x05\x03\x00\x01" + bytes(6))
        assert read_exact(sock, 4) == b"\x05\x00\x00\x01"
        relay_port = int.from_bytes(read_exact(sock, 6)[4:], "big")
        yield sock, relay_port


@contextlib.contextmanager
def open_http_connect(proxy_port, target_host, target_port):
    sock = socket.create_connection((HOST, proxy_port), timeout=8)
    try:
        req = f"CONNECT {target_host}:{target_port} HTTP/1.1\r\nHost: {target_host}:{target_port}\r\n\r\n"
        sock.sendall(req.encode())
        buf = b""
        while b"\r\n\r\n" not in buf:
            chunk = sock.recv(4096)
            if not chunk:
                raise ConnectionError(f"CONNECT EOF: {buf!r}")
            buf += chunk
        status_line = buf.split(b"\r\n", 1)[0].decode()
        assert " 200 " in status_line, status_line
        yield sock
    finally:
        sock.close()


def curl_via_https_proxy(https_port, https_ca, https_pw, url, method="GET", body=b"", ca=None, http2=False):
    cmd = [
        "curl", "-sS", "-i", "--max-time", "8",
        "--proxy", f"https://vpn:{https_pw}@{HOST}:{https_port}",
        "--proxy-cacert", str(https_ca),
        "-X", method,
        "--http2" if http2 else "--http1.1",
    ]
    if ca:
        cmd += ["--cacert", str(ca)]
    if body:
        cmd += ["-H", "Content-Type: text/plain", "--data-binary", body.decode()]
    cmd.append(url)
    proc = subprocess.run(cmd, capture_output=True)
    if proc.returncode != 0:
        raise RuntimeError(
            f"curl rc={proc.returncode}: {proc.stderr.decode(errors='replace').splitlines()[0]}"
        )
    parts = proc.stdout.split(b"\r\n\r\n")
    idx = 0
    # Skip CONNECT 200 header block(s) from the HTTPS proxy tunnel
    while idx < len(parts) - 1 and parts[idx].startswith(b"HTTP/") and (
        b"Connection established" in parts[idx]
        or parts[idx].splitlines()[0].endswith(b" 200 OK") and len(parts[idx].splitlines()) <= 3 and b"content-length:" not in parts[idx].lower() and b"content-type:" not in parts[idx].lower()
    ):
        idx += 1
    head = parts[idx].decode(errors="replace")
    resp_body = b"\r\n\r\n".join(parts[idx + 1:])
    lines = head.split("\r\n")
    proto_ver = lines[0].split()[0]
    status = int(lines[0].split()[1])
    hdrs = {"_proto": proto_ver}
    for line in lines[1:]:
        if ":" in line:
            k, v = line.split(":", 1)
            hdrs[k.strip().lower()] = v.strip()
    return status, hdrs, resp_body


class TransportAdapter:
    def __init__(self, proto, admin_port, https_port, https_ca, https_pw, socks_port=None):
        self.proto = proto
        self.admin_port = admin_port
        self.https_port = https_port
        self.https_ca = https_ca
        self.https_pw = https_pw
        self.socks_port = socks_port

    def http1(self, scheme, host, port, method, path, body=b"", ca=None):
        if self.proto == "https_proxy":
            url = (
                f"{scheme}://{host}:{port}{path}"
                if (scheme == "http" and port != 80) or (scheme == "https" and port != 443)
                else f"{scheme}://{host}{path}"
            )
            return curl_via_https_proxy(
                self.https_port, self.https_ca, self.https_pw, url, method=method, body=body, ca=ca
            )

        if self.proto == "http_proxy" and scheme == "http":
            conn = http.client.HTTPConnection(HOST, self.admin_port, timeout=8)
            try:
                hdrs = {"Host": f"{host}:{port}" if port != 80 else host}
                if body:
                    hdrs["Content-Type"] = "text/plain"
                    hdrs["Content-Length"] = str(len(body))
                url = f"http://{host}:{port}{path}" if port != 80 else f"http://{host}{path}"
                conn.request(method, url, body=body if body else None, headers=hdrs)
                resp = conn.getresponse()
                return resp.status, {k.lower(): v for k, v in resp.getheaders()}, resp.read()
            finally:
                conn.close()

        connect_host = host if self.proto in ("http_proxy", "socks5") else DEST_IP
        with contextlib.ExitStack() as stack:
            if self.proto == "http_proxy":
                sock = stack.enter_context(open_http_connect(self.admin_port, connect_host, port))
            elif self.proto == "socks5":
                sock = stack.enter_context(open_socks_tcp(self.admin_port, connect_host, port))
            else:
                sock = stack.enter_context(open_socks_tcp(self.socks_port, connect_host, port))

            if scheme == "https":
                ctx = ssl.create_default_context(cafile=str(ca))
                ctx.set_alpn_protocols(["http/1.1"])
                sock = stack.enter_context(ctx.wrap_socket(sock, server_hostname=host))

            host_hdr = (
                f"{host}:{port}"
                if (scheme == "http" and port != 80) or (scheme == "https" and port != 443)
                else host
            )
            lines = [f"{method} {path} HTTP/1.1", f"Host: {host_hdr}", "Connection: close"]
            if body:
                lines.append("Content-Type: text/plain")
                lines.append(f"Content-Length: {len(body)}")
            sock.sendall(("\r\n".join(lines) + "\r\n\r\n").encode() + body)
            resp = http.client.HTTPResponse(sock)
            resp.begin()
            return resp.status, {k.lower(): v for k, v in resp.getheaders()}, resp.read()

    def http2_dual(self, host, ca):
        if self.proto == "https_proxy":
            st_blk, hdrs_blk, _ = curl_via_https_proxy(
                self.https_port, self.https_ca, self.https_pw,
                f"https://{host}/blocked", method="GET", ca=ca, http2=True,
            )
            assert st_blk == 451 and hdrs_blk.get("_proto") == "HTTP/2", (st_blk, hdrs_blk)
            st, hdrs, bd = curl_via_https_proxy(
                self.https_port, self.https_ca, self.https_pw,
                f"https://{host}/echo", method="POST", body=PAYLOAD, ca=ca, http2=True,
            )
            assert st == 200 and hdrs.get("_proto") == "HTTP/2" and hdrs.get("x-test-out") == "yes" and bd == b"hello-client", (st, hdrs, bd)
            return

        connect_host = host if self.proto in ("http_proxy", "socks5") else DEST_IP
        ctx = ssl.create_default_context(cafile=str(ca))
        ctx.set_alpn_protocols(["h2"])
        with contextlib.ExitStack() as stack:
            if self.proto == "http_proxy":
                tcp = stack.enter_context(open_http_connect(self.admin_port, connect_host, 443))
            elif self.proto == "socks5":
                tcp = stack.enter_context(open_socks_tcp(self.admin_port, connect_host, 443))
            else:
                tcp = stack.enter_context(open_socks_tcp(self.socks_port, connect_host, 443))
            stream = stack.enter_context(ctx.wrap_socket(tcp, server_hostname=host))
            assert stream.selected_alpn_protocol() == "h2", stream.selected_alpn_protocol()
            conn = H2Connection()
            conn.initiate_connection()
            pending = {1, 3, 5}
            headers, bodies = {}, {sid: bytearray() for sid in pending}
            for sid, method, path, data in [
                (1, "POST", "/blocked", PAYLOAD),
                (3, "POST", "/echo", PAYLOAD),
                (5, "GET", "/mock-inline", b""),
            ]:
                hdrs = [(":method", method), (":scheme", "https"), (":authority", host), (":path", path)]
                if data:
                    hdrs += [("content-type", "text/plain"), ("content-length", str(len(data)))]
                    conn.send_headers(sid, hdrs)
                    conn.send_data(sid, data, end_stream=True)
                else:
                    conn.send_headers(sid, hdrs, end_stream=True)
            stream.sendall(conn.data_to_send())
            while pending:
                data = stream.recv(65536)
                assert data, pending
                for event in conn.receive_data(data):
                    if isinstance(event, ResponseReceived):
                        headers[event.stream_id] = dict(event.headers)
                    elif isinstance(event, H2Data):
                        bodies[event.stream_id].extend(event.data)
                        conn.acknowledge_received_data(event.flow_controlled_length, event.stream_id)
                    elif isinstance(event, StreamEnded):
                        pending.remove(event.stream_id)
                    elif isinstance(event, StreamReset):
                        raise AssertionError(event)
                stream.sendall(conn.data_to_send())
            assert headers[1][b":status"] == b"451", headers[1]
            assert headers[3][b":status"] == b"200" and headers[3].get(b"x-test-out") == b"yes" and bodies[3] == b"hello-client", (headers[3], bodies[3])
            assert headers[5][b":status"] == b"201" and headers[5].get(b"x-forged") == b"inline" and json.loads(bodies[5]) == {"forged": True, "source": "inline"}

    def http3_matrix(self, host, ca):
        if self.proto in ("http_proxy", "https_proxy"):
            return "N/A (TCP-only proxy)"
        sp = self.admin_port if self.proto == "socks5" else self.socks_port

        class H3Proto(QuicConnectionProtocol):
            def __init__(self, *args, **kwargs):
                super().__init__(*args, **kwargs)
                self.http = H3Connection(self._quic)
                self.pending = {}

            def quic_event_received(self, event):
                for evt in self.http.handle_event(event):
                    if isinstance(evt, (DataReceived, HeadersReceived)):
                        fut, hdrs, body = self.pending[evt.stream_id]
                        if isinstance(evt, HeadersReceived):
                            hdrs.update(evt.headers)
                        else:
                            body.extend(evt.data)
                        if evt.stream_ended:
                            fut.set_result((hdrs, bytes(body)))

            async def send_req(self, method, path, body=b""):
                sid = self._quic.get_next_available_stream_id()
                fut = asyncio.get_running_loop().create_future()
                self.pending[sid] = (fut, {}, bytearray())
                hdrs = [
                    (b":method", method.encode()),
                    (b":scheme", b"https"),
                    (b":authority", host.encode()),
                    (b":path", path.encode()),
                ]
                if body:
                    hdrs += [(b"content-type", b"text/plain"), (b"content-length", str(len(body)).encode())]
                    self.http.send_headers(sid, hdrs)
                    self.http.send_data(sid, body, end_stream=True)
                else:
                    self.http.send_headers(sid, hdrs, end_stream=True)
                self.transmit()
                try:
                    return await fut
                finally:
                    self.pending.pop(sid, None)

        async def run_h3(local_udp_port):
            cfg = QuicConfiguration(
                is_client=True, alpn_protocols=H3_ALPN, server_name=host, cafile=str(ca), idle_timeout=4
            )
            async with connect(HOST, local_udp_port, configuration=cfg, create_protocol=H3Proto) as sess:
                blk, echo, inline, rb = await asyncio.gather(
                    sess.send_req("GET", "/blocked"),
                    sess.send_req("POST", "/echo", PAYLOAD),
                    sess.send_req("GET", "/mock-inline"),
                    sess.send_req("GET", "/res-body"),
                )
                assert blk[0][b":status"] == b"451", blk
                assert echo[0][b":status"] == b"200" and echo[0].get(b"x-test-out") == b"yes" and echo[1] == b"hello-client", echo
                assert inline[0][b":status"] == b"201" and inline[0].get(b"x-forged") == b"inline" and json.loads(inline[1]) == {"forged": True, "source": "inline"}, inline
                assert rb[0][b":status"] == b"201" and rb[0].get(b"x-forged") == b"resbody" and json.loads(rb[1]) == {"replaced": True}, rb

        with open_socks_udp(sp) as (_, relay_port), socket.socket(type=socket.SOCK_DGRAM) as sock:
            sock.bind((HOST, 0))
            stop = threading.Event()
            dest_hdr = b"\x03" + bytes([len(host)]) + host.encode() if self.proto == "socks5" else DEST_BYTES

            def fwd():
                client_addr = None
                while not stop.is_set():
                    if not select.select([sock], [], [], 0.05)[0]:
                        continue
                    data, addr = sock.recvfrom(65535)
                    if addr == (HOST, relay_port):
                        atyp = data[3]
                        offset = 10 if atyp == 1 else (7 + data[4] if atyp == 3 else 22)
                        sock.sendto(data[offset:], client_addr)
                    else:
                        client_addr = addr
                        sock.sendto(bytes(3) + dest_hdr + b"\x01\xbb" + data, (HOST, relay_port))

            worker = threading.Thread(target=fwd, daemon=True)
            worker.start()
            try:
                asyncio.run(asyncio.wait_for(run_h3(sock.getsockname()[1]), 10))
                return "PASS"
            finally:
                stop.set()
                worker.join()


def run(folder: Path, binary: Path, sing_box_bin: Path):
    data = folder / "data"
    ca = data / "certs/ca.crt"
    mock_file = folder / "disk-mock.json"
    mock_file.write_text(json.dumps({"forged": True, "source": "disk-file"}))
    pass_cert, pass_key = make_self_signed_cert(folder, PASS_NAME)

    with (
        http.server.ThreadingHTTPServer((HOST, 0), OriginHandler) as http_origin,
        http.server.ThreadingHTTPServer((HOST, 0), OriginHandler) as pass_https_origin,
    ):
        ssl_ctx = ssl.SSLContext(ssl.PROTOCOL_TLS_SERVER)
        ssl_ctx.load_cert_chain(certfile=str(pass_cert), keyfile=str(pass_key))
        pass_https_origin.socket = ssl_ctx.wrap_socket(pass_https_origin.socket, server_side=True)
        threading.Thread(target=http_origin.serve_forever, daemon=True).start()
        threading.Thread(target=pass_https_origin.serve_forever, daemon=True).start()

        fixture = ROOT / "e2e-tests/rules/udp_tunnels/protocol_rules_parity.txt"
        rules = folder / "rules.txt"
        rules.write_text(
            fixture.read_text()
            .replace("__HTTP_PORT__", str(http_origin.server_port))
            .replace("__MOCK_FILE__", str(mock_file))
            .replace("__PASS_HTTPS_PORT__", str(pass_https_origin.server_port))
        )

        admin = free_port()
        ports = {p + "_port": free_port() for p in ["https", *VPN_PROTOS]}
        cli = []
        for key, value in ports.items():
            cli += ["--https" if key == "https_port" else "--" + key.replace("_", "-"), str(value)]

        cmd = [
            str(binary), "start",
            "--host", HOST, "--port", str(admin),
            "--vpn", "--vpn-bind", HOST, "--vpn-name", HOST,
            "--rules-file", str(rules),
            "--access-mode", "allow_all",
            "--no-system-proxy",
            "--unsafe-ssl",
            *cli,
        ]
        env = dict(
            BIFROST_DATA_DIR=str(data),
            BIFROST_DISABLE_TRAY="1",
            BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT="1",
            BIFROST_SYSTEM_PROXY_DISABLE_LAUNCHD_INSTALL="1",
            BIFROST_SYSTEM_PROXY_DISABLE_LIFECYCLE_HELPER="1",
        )

        with running(folder, cmd, admin, **env):
            for _ in range(60):
                if len(api(admin, "/config/vpn/listeners")) == 6:
                    break
                time.sleep(0.05)

            keys = json.loads((data / "vpn/credentials.json").read_text())
            https_pw = keys["https_password"]
            https_ca = data / "https-proxy/ca.crt"

            for proto in ALL_PROTOS:
                with contextlib.ExitStack() as stack:
                    sp = stack.enter_context(sb_client(folder, sing_box_bin, proto, ports)) if proto in VPN_PROTOS else None
                    ad = TransportAdapter(proto, admin, ports["https_port"], https_ca, https_pw, sp)

                    # 1. Global intercept OFF: HTTP/HTTPS/SOCKS5 run plain HTTP rules; VPN tunnels stay opt-in passthrough
                    api(admin, "/config/tls", dict(enable_tls_interception=False, intercept_include=[], intercept_exclude=[]))
                    st_off, hdrs_off, bd_off = ad.http1("http", OFF_NAME, 80, "GET", "/mock")
                    if proto in ("http_proxy", "socks5", "https_proxy"):
                        assert st_off == 200 and hdrs_off.get("x-mode") == "off" and json.loads(bd_off) == {"ok": True, "mode": "off"}, (proto, st_off, hdrs_off, bd_off)
                    else:
                        assert st_off == 200 and bd_off == b"origin-passthrough", (proto, st_off, bd_off)
                    if proto == "https_proxy":
                        st_sp, hdrs_sp, bd_sp = ad.http1("https", HTTPS_OFF_NAME, 443, "GET", "/pass", ca=pass_cert)
                        assert st_sp == 200 and hdrs_sp.get("x-should-not-auto-intercept") is None and bd_sp == b"origin-tls-passthrough-ok", (proto, st_sp, hdrs_sp, bd_sp)

                    # 2. Global intercept OFF + domain whitelist: vpn.test decoded on ALL 8 protocols
                    api(admin, "/config/tls", dict(enable_tls_interception=False, intercept_include=[VPN_NAME], intercept_exclude=[]))
                    st_wl, hdrs_wl, bd_wl = ad.http1("https", VPN_NAME, 443, "GET", "/mock-inline", ca=ca)
                    assert st_wl == 201 and hdrs_wl.get("x-forged") == "inline" and json.loads(bd_wl) == {"forged": True, "source": "inline"}, (proto, st_wl, hdrs_wl, bd_wl)
                    st_rel, _, bd_rel = ad.http1("http", RELAY_NAME, 80, "GET", "/blocked")
                    if proto in VPN_PROTOS:
                        assert st_rel == 200 and bd_rel == b"origin-passthrough", (proto, st_rel, bd_rel)
                    else:
                        assert st_rel == 451, (proto, st_rel)

                    # 3. Enable global TLS interception for full parity suite
                    api(admin, "/config/tls", dict(enable_tls_interception=True, intercept_include=[], intercept_exclude=[]))

                    # 3a. Plain HTTP forward + req/res headers + req/res body replace
                    st, hdrs, bd = ad.http1("http", VPN_NAME, 80, "POST", "/echo", body=PAYLOAD)
                    assert st == 200 and hdrs.get("x-test-out") == "yes" and bd == b"hello-client", (proto, "HTTP echo", st, hdrs, bd)

                    # 3b. HTTPS (H1.1) TLS decode + forward + header/body replace
                    st, hdrs, bd = ad.http1("https", VPN_NAME, 443, "POST", "/echo", body=PAYLOAD, ca=ca)
                    assert st == 200 and hdrs.get("x-test-out") == "yes" and bd == b"hello-client", (proto, "HTTPS H1 echo", st, hdrs, bd)

                    # 3c. HTTPS (H2) concurrent streams (451 + echo rewrite + inline file mock)
                    ad.http2_dual(VPN_NAME, ca)

                    # 3d. Native HTTP/3 (QUIC/UDP) on all 6 UDP-capable protocols (SOCKS5 + 5 VPN)
                    h3_res = ad.http3_matrix(VPN_NAME, ca)
                    if proto not in ("http_proxy", "https_proxy"):
                        assert h3_res == "PASS", (proto, h3_res)

                    # 3e. Spoofing: statusCode, resBody, disk file://, inline file://, inline tpl://, inline rawfile://, redirect://
                    st, _, _ = ad.http1("https", VPN_NAME, 443, "GET", "/blocked", ca=ca)
                    assert st == 451, (proto, "statusCode", st)

                    st, hdrs, bd = ad.http1("https", VPN_NAME, 443, "GET", "/res-body", ca=ca)
                    assert st == 201 and hdrs.get("x-forged") == "resbody" and json.loads(bd) == {"replaced": True}, (proto, "resBody", st, hdrs, bd)

                    st, hdrs, bd = ad.http1("https", VPN_NAME, 443, "GET", "/mock-file", ca=ca)
                    assert st == 200 and hdrs.get("x-forged") == "disk" and json.loads(bd) == {"forged": True, "source": "disk-file"}, (proto, "disk file", st, hdrs, bd)

                    for scheme, port in [("http", 80), ("https", 443)]:
                        st, hdrs, bd = ad.http1(scheme, VPN_NAME, port, "GET", "/mock-inline", ca=ca if scheme == "https" else None)
                        assert st == 201 and hdrs.get("x-forged") == "inline" and json.loads(bd) == {"forged": True, "source": "inline"}, (proto, scheme, "inline file", st, hdrs, bd)

                    st, hdrs, bd = ad.http1("https", VPN_NAME, 443, "GET", "/mock-tpl", ca=ca)
                    assert st == 202 and hdrs.get("x-forged") == "tpl" and json.loads(bd) == {"host": VPN_NAME, "method": "GET", "path": "/mock-tpl"}, (proto, "tpl", st, hdrs, bd)

                    st, hdrs, bd = ad.http1("https", VPN_NAME, 443, "GET", "/mock-raw", ca=ca)
                    assert st == 212 and hdrs.get("x-raw") == "ok" and hdrs.get("x-extra") == "yes" and bd == b"raw-inline-body", (proto, "rawfile", st, hdrs, bd)

                    st, hdrs, _ = ad.http1("https", VPN_NAME, 443, "GET", "/redir-301", ca=ca)
                    assert st == 301 and hdrs.get("location") == "https://perm.example/next" and hdrs.get("x-redir") == "301", (proto, "redirect 301", st, hdrs)

                    st, hdrs, _ = ad.http1("https", VPN_NAME, 443, "GET", "/redir", ca=ca)
                    assert st == 302 and hdrs.get("location") == "https://redirected.example/target" and hdrs.get("x-redir") == "yes", (proto, "redirect", st, hdrs)

                    # 3f. tlsPassthrough:// returns real origin TLS certificate + body without MITM
                    st, _, bd = ad.http1("https", PASS_NAME, 443, "GET", "/pass", ca=pass_cert)
                    assert st == 200 and bd == b"origin-tls-passthrough-ok", (proto, "tlsPassthrough", st, bd)

                    print(f"PASS {proto}: ALL rules, decoding (H1/H2{'/H3' if h3_res == 'PASS' else ''}), spoofing (status/resBody/file-inline/file-disk/tpl/rawfile), redirect (301/302), passthrough", flush=True)

            # 4. Verify Traffic records captured for all 8 protocols
            time.sleep(0.4)
            records = api(admin, "/traffic?limit=500")["records"]
            port_map = {
                "http_proxy": admin,
                "socks5": admin,
                "https_proxy": ports["https_port"],
                **{p: ports[p + "_port"] for p in VPN_PROTOS},
            }
            for proto, expected_port in port_map.items():
                matched = [r for r in records if r.get("lp") == expected_port and VPN_NAME in str(r)]
                assert matched, f"no traffic records found for {proto} on port {expected_port}"
            print("PASS traffic records captured across all 8 protocols", flush=True)

        http_origin.shutdown()
        pass_https_origin.shutdown()
    time.sleep(0.5)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("run without -O so assertions stay active")
    with tempfile.TemporaryDirectory(prefix=".bifrost-e2e-parity-", dir=ROOT) as tmp:
        run(
            Path(tmp),
            Path(os.environ["BIFROST_BIN"]).resolve(),
            Path(os.environ["SING_BOX_BIN"]).resolve(),
        )
